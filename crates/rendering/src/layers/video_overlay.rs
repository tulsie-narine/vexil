use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use cap_project::VideoSegment;

use crate::{
    DecodedFrame, PixelFormat, ProjectUniforms, RenderVideoConstants, RenderingError,
    composite_frame::CompositeVideoFramePipeline,
    decoder::{self, AsyncVideoDecoderHandle},
    layers::image::{ImageUniforms, OverlayQuadPipeline, overlay_uniforms},
    yuv_converter::{YuvConverterPipelines, YuvToRgbaConverter},
};

const REALTIME_FRAME_TIMEOUT: Duration = Duration::from_millis(40);
const IDLE_SLOT_PREPARES: u64 = 300;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VideoOverlayMode {
    Realtime,
    #[default]
    Still,
    Export,
}

enum DecoderState {
    Pending(tokio::task::JoinHandle<Result<AsyncVideoDecoderHandle, String>>),
    Ready(AsyncVideoDecoderHandle),
    Failed(String),
}

struct Slot {
    decoder: DecoderState,
    converter: Option<YuvToRgbaConverter>,
    texture: Option<wgpu::Texture>,
    last_frame: Option<i64>,
    last_source_time: Option<f64>,
    cached_group: Option<(ImageUniforms, wgpu::Texture, wgpu::BindGroup)>,
    last_used: u64,
}

pub(crate) struct VisibleVideo<'a> {
    pub segment: &'a VideoSegment,
    pub uniforms: ImageUniforms,
    pub source_time: f64,
}

pub(crate) fn visible_videos(
    segments: &[VideoSegment],
    frame_number: u32,
    frame_rate: u32,
    output_size: (u32, u32),
) -> Vec<VisibleVideo<'_>> {
    if frame_rate == 0 {
        return Vec::new();
    }
    let time = f64::from(frame_number) / f64::from(frame_rate);
    let mut videos: Vec<_> = segments
        .iter()
        .enumerate()
        .filter(|(_, segment)| segment.is_active_at(time) && !segment.path.is_empty())
        .filter_map(|(index, segment)| {
            let uniforms = overlay_uniforms(
                segment.center,
                segment.size,
                segment.rotation,
                segment.opacity,
                segment.rounding,
                segment.flip_x,
                segment.flip_y,
                output_size,
            )?
            .with_border(
                segment.border_width,
                &segment.border_color,
                segment.border_gradient_color.as_deref(),
            )
            .with_content(segment.content_zoom, segment.content_x, segment.content_y);
            let last_frame = if segment.source_duration > 0.0 {
                (segment.source_duration - 0.5 / f64::from(segment.fps.max(1))).max(0.0)
            } else {
                f64::MAX
            };
            let source_time = segment.source_time_at(time).min(last_frame);
            source_time.is_finite().then_some((
                index,
                VisibleVideo {
                    segment,
                    uniforms,
                    source_time,
                },
            ))
        })
        .collect();
    videos.sort_unstable_by_key(|(index, video)| (video.segment.track, *index));
    videos.into_iter().map(|(_, video)| video).collect()
}

fn source_frame_index(source_time: f64, fps: u32) -> i64 {
    (source_time * f64::from(fps.max(1)) + 1e-6).floor() as i64
}

pub struct VideoOverlayLayer {
    quad: OverlayQuadPipeline,
    yuv_pipelines: Option<Arc<YuvConverterPipelines>>,
    slots: HashMap<(PathBuf, u32), Slot>,
    draws: Vec<wgpu::BindGroup>,
    draw_tracks: Vec<u32>,
    counter: u64,
}

impl VideoOverlayLayer {
    pub fn new(device: &wgpu::Device) -> Self {
        Self {
            quad: OverlayQuadPipeline::new(device),
            yuv_pipelines: None,
            slots: HashMap::new(),
            draws: Vec::new(),
            draw_tracks: Vec::new(),
            counter: 0,
        }
    }

    pub fn has_content(&self) -> bool {
        !self.draws.is_empty()
    }

    pub fn has_track(&self, track: u32) -> bool {
        self.draw_tracks.contains(&track)
    }

    pub fn render(&self, pass: &mut wgpu::RenderPass<'_>) {
        if self.has_content() {
            self.quad.draw(pass, &self.draws);
        }
    }

    pub fn render_track(&self, pass: &mut wgpu::RenderPass<'_>, track: u32) {
        if !self.has_content() {
            return;
        }
        self.quad.draw(
            pass,
            self.draws
                .iter()
                .zip(&self.draw_tracks)
                .filter(|(_, draw_track)| **draw_track == track)
                .map(|(group, _)| group),
        );
    }

    pub async fn prepare(
        &mut self,
        constants: &RenderVideoConstants,
        uniforms: &ProjectUniforms,
        mode: VideoOverlayMode,
    ) -> Result<(), RenderingError> {
        self.draws.clear();
        self.draw_tracks.clear();
        self.counter = self.counter.saturating_add(1);
        let Some(timeline) = &uniforms.project.timeline else {
            self.slots.clear();
            return Ok(());
        };
        let project_path = &constants.recording_meta.project_path;
        let referenced: HashSet<_> = timeline
            .video_segments
            .iter()
            .filter(|segment| !segment.path.is_empty())
            .map(|segment| (project_path.join(&segment.path), segment.track))
            .collect();
        let videos = visible_videos(
            &timeline.video_segments,
            uniforms.frame_number,
            uniforms.frame_rate,
            uniforms.output_size,
        );
        let active: HashSet<_> = videos
            .iter()
            .map(|video| (project_path.join(&video.segment.path), video.segment.track))
            .collect();
        let counter = self.counter;
        self.slots.retain(|key, slot| {
            referenced.contains(key)
                && (active.contains(key)
                    || counter.saturating_sub(slot.last_used) < IDLE_SLOT_PREPARES)
        });

        for video in videos {
            let key = (project_path.join(&video.segment.path), video.segment.track);
            if let Some(texture) = self
                .prepare_slot(constants, &key, &video, mode, uniforms.frame_number)
                .await?
            {
                let fitted = video.uniforms.cover_fit(texture.width(), texture.height());
                let slot = self.slots.get_mut(&key).expect("slot was just prepared");
                let group = match &slot.cached_group {
                    Some((cached_uniforms, cached_texture, group))
                        if *cached_uniforms == fitted && *cached_texture == texture =>
                    {
                        group.clone()
                    }
                    _ => {
                        let group =
                            self.quad
                                .bind_group(&constants.device, &texture, fitted);
                        slot.cached_group = Some((fitted, texture, group.clone()));
                        group
                    }
                };
                self.draws.push(group);
                self.draw_tracks.push(video.segment.track);
            }
        }
        Ok(())
    }

    async fn prepare_slot(
        &mut self,
        constants: &RenderVideoConstants,
        key: &(PathBuf, u32),
        video: &VisibleVideo<'_>,
        mode: VideoOverlayMode,
        frame_number: u32,
    ) -> Result<Option<wgpu::Texture>, RenderingError> {
        let segment = video.segment;
        let fps = segment.fps.max(1);
        let counter = self.counter;
        let slot = self.slots.entry(key.clone()).or_insert_with(|| Slot {
            decoder: DecoderState::Pending(tokio::spawn(decoder::spawn_decoder(
                "overlay",
                key.0.clone(),
                fps,
                0.0,
                cfg!(target_os = "macos"),
            ))),
            converter: None,
            texture: None,
            last_frame: None,
            last_source_time: None,
            cached_group: None,
            last_used: counter,
        });
        slot.last_used = counter;

        if let DecoderState::Pending(handle) = &mut slot.decoder
            && (mode != VideoOverlayMode::Realtime || handle.is_finished())
        {
            slot.decoder = match handle.await {
                Ok(Ok(decoder)) => DecoderState::Ready(decoder),
                Ok(Err(error)) => DecoderState::Failed(error),
                Err(error) => DecoderState::Failed(error.to_string()),
            };
            if let DecoderState::Failed(error) = &slot.decoder {
                tracing::warn!(path = %key.0.display(), %error, "Overlay video decoder failed");
            }
        }
        let decoder = match &slot.decoder {
            DecoderState::Ready(decoder) => decoder,
            DecoderState::Pending(_) => return Ok(slot.texture.clone()),
            DecoderState::Failed(error) => {
                return if mode == VideoOverlayMode::Export {
                    Err(overlay_error(&key.0, error))
                } else {
                    Ok(None)
                };
            }
        };

        let frame_index = source_frame_index(video.source_time, fps);
        if slot.texture.is_some() && slot.last_frame == Some(frame_index) {
            slot.last_source_time = Some(video.source_time);
            return Ok(slot.texture.clone());
        }

        let time = video.source_time as f32;
        let frame = match mode {
            VideoOverlayMode::Realtime => {
                tokio::time::timeout(REALTIME_FRAME_TIMEOUT, decoder.get_frame(time))
                    .await
                    .ok()
                    .flatten()
            }
            VideoOverlayMode::Still => decoder.get_frame_initial(time).await,
            VideoOverlayMode::Export => {
                let initial = slot.last_source_time.is_none_or(|last| {
                    video.source_time < last || video.source_time - last > 1.0
                });
                let end = if segment.source_duration > 0.0 {
                    segment.source_duration
                } else {
                    video.source_time + 1.0
                };
                let frame = decoder
                    .get_frame_for_clip(time, initial, end)
                    .await
                    .map_err(|error| RenderingError::export_decode(frame_number, error))?;
                Some(frame.ok_or(RenderingError::FrameUndecodable { frame_number })?)
            }
        };
        slot.last_source_time = Some(video.source_time);
        let Some(frame) = frame else {
            return Ok(slot.texture.clone());
        };

        let pipelines = self
            .yuv_pipelines
            .get_or_insert_with(|| Arc::new(YuvConverterPipelines::new(&constants.device)))
            .clone();
        match upload_frame(&constants.device, &constants.queue, slot, pipelines, &frame) {
            Ok(()) => {
                slot.last_frame = Some(frame_index);
                Ok(slot.texture.clone())
            }
            Err(error) if mode == VideoOverlayMode::Export => Err(overlay_error(&key.0, &error)),
            Err(error) => {
                tracing::warn!(path = %key.0.display(), %error, "Overlay video upload failed");
                Ok(slot.texture.clone())
            }
        }
    }
}

fn overlay_error(path: &Path, reason: &str) -> RenderingError {
    RenderingError::OverlayVideoFailed {
        path: path.display().to_string(),
        reason: reason.to_string(),
    }
}

fn upload_frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    slot: &mut Slot,
    pipelines: Arc<YuvConverterPipelines>,
    frame: &DecodedFrame,
) -> Result<(), String> {
    let (width, height) = (frame.width(), frame.height());
    if width == 0 || height == 0 {
        return Err("empty frame".to_string());
    }
    let texture = match &slot.texture {
        Some(texture) if texture.width() == width && texture.height() == height => {
            texture.clone()
        }
        _ => CompositeVideoFramePipeline::create_frame_texture(device, width, height),
    };
    let extent = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    match frame.format() {
        PixelFormat::Rgba => {
            let data = frame.data();
            if (data.len() as u64) < u64::from(width) * u64::from(height) * 4 {
                return Err("short RGBA frame".to_string());
            }
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                data,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(width * 4),
                    rows_per_image: Some(height),
                },
                extent,
            );
        }
        PixelFormat::Nv12 | PixelFormat::Yuv420p => {
            let converter = slot
                .converter
                .get_or_insert_with(|| YuvToRgbaConverter::new_with_shared_pipelines(device, pipelines));
            converter.set_matrix(frame.matrix());
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Overlay video conversion"),
            });
            let converted = if frame.format() == PixelFormat::Nv12 {
                let (Some(y), Some(uv)) = (frame.y_plane(), frame.uv_plane()) else {
                    return Err("NV12 frame has no CPU planes".to_string());
                };
                converter
                    .convert_nv12_to_encoder(
                        device,
                        queue,
                        &mut encoder,
                        y,
                        uv,
                        width,
                        height,
                        frame.y_stride(),
                        frame.uv_stride(),
                    )
                    .map(|_| ())
            } else {
                let (Some(y), Some(u), Some(v)) = (frame.y_plane(), frame.u_plane(), frame.v_plane())
                else {
                    return Err("YUV420p frame has no CPU planes".to_string());
                };
                converter
                    .convert_yuv420p_to_encoder(
                        device,
                        queue,
                        &mut encoder,
                        y,
                        u,
                        v,
                        width,
                        height,
                        frame.y_stride(),
                        frame.uv_stride(),
                    )
                    .map(|_| ())
            };
            converted.map_err(|error| error.to_string())?;
            let Some(output) = converter.output_texture() else {
                return Err("YUV converter has no output".to_string());
            };
            if output.width() < width || output.height() < height {
                return Err("YUV converter output is smaller than the frame".to_string());
            }
            encoder.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: output,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyTextureInfo {
                    texture: &texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                extent,
            );
            queue.submit(Some(encoder.finish()));
        }
    }
    slot.texture = Some(texture);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cap_project::XY;

    fn segment(track: u32) -> VideoSegment {
        VideoSegment {
            start: 1.0,
            end: 3.0,
            track,
            path: "content/videos/a/display.mp4".to_owned(),
            fps: 30,
            source_duration: 1.5,
            trim_start: 0.25,
            center: XY::new(0.5, 0.5),
            size: XY::new(0.5, 0.5),
            ..Default::default()
        }
    }

    #[test]
    fn video_timing_order_trim_and_invalid_geometry() {
        let videos = [segment(2), segment(1)];
        let visible = visible_videos(&videos, 45, 30, (64, 64));
        assert_eq!(visible.len(), 2);
        assert_eq!(visible[0].segment.track, 1);
        assert_eq!(visible[0].uniforms.center_size, [32.0, 32.0, 32.0, 32.0]);
        assert!((visible[0].source_time - 0.75).abs() < 1e-9);

        let clamped = visible_videos(&videos, 85, 30, (64, 64));
        assert!((clamped[0].source_time - (1.5 - 0.5 / 30.0)).abs() < 1e-9);

        for frame in [0, 29, 90] {
            assert!(visible_videos(&videos, frame, 30, (64, 64)).is_empty());
        }
        assert!(visible_videos(&videos, 45, 0, (64, 64)).is_empty());
        assert!(visible_videos(&videos, 45, 30, (0, 64)).is_empty());

        let mut hidden = segment(0);
        hidden.opacity = 0.0;
        let mut disabled = segment(0);
        disabled.enabled = false;
        let mut empty = segment(0);
        empty.path.clear();
        let mut offscreen = segment(0);
        offscreen.center = XY::new(5.0, 5.0);
        let mut nan = segment(0);
        nan.rotation = f32::NAN;
        assert!(visible_videos(&[hidden, disabled, empty, offscreen, nan], 45, 30, (64, 64)).is_empty());

        assert_eq!(source_frame_index(0.75, 30), 22);
        assert_eq!(source_frame_index(1.0, 30), 30);
    }
}
