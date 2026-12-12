//! A still picture used in place of a camera, added in the editor to a
//! recording made without a camera.
//!
//! Every picture is normalized once, when it is chosen: turned upright, made
//! opaque, scaled to at most [`MAX_EDGE`] and saved as a JPEG. The renderer
//! then only ever reads that small file.

use std::path::Path;

use image::{DynamicImage, ImageDecoder as _, RgbImage};

pub(crate) const EXTENSIONS: &[&str] = crate::import::OVERLAY_IMAGE_EXTENSIONS;
const MAX_EDGE: u32 = 1024;
const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
const JPEG_QUALITY: u8 = 90;

fn decode_upright(source: &Path) -> Result<DynamicImage, String> {
    let metadata = std::fs::metadata(source).map_err(|error| error.to_string())?;
    if !metadata.is_file() || metadata.len() > MAX_SOURCE_BYTES {
        return Err("Pictures must be 64 MiB or smaller".into());
    }
    let mut decoder = image::ImageReader::open(source)
        .map_err(|error| error.to_string())?
        .with_guessed_format()
        .map_err(|error| error.to_string())?
        .into_decoder()
        .map_err(|error| error.to_string())?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder).map_err(|error| error.to_string())?;
    image.apply_orientation(orientation);
    Ok(image)
}

/// Flattened onto white: the camera slot is drawn opaque wherever it appears.
pub(crate) fn normalize(source: &Path) -> Result<RgbImage, String> {
    let image = decode_upright(source)?;
    if image.width() == 0 || image.height() == 0 {
        return Err("This picture is empty".into());
    }
    let image = if image.width().max(image.height()) > MAX_EDGE {
        image.resize(MAX_EDGE, MAX_EDGE, image::imageops::FilterType::Lanczos3)
    } else {
        image
    };
    let rgba = image.into_rgba8();
    let mut rgb = RgbImage::new(rgba.width(), rgba.height());
    for (out, pixel) in rgb.pixels_mut().zip(rgba.pixels()) {
        let alpha = u16::from(pixel[3]);
        for channel in 0..3 {
            out[channel] =
                ((u16::from(pixel[channel]) * alpha + 255 * (255 - alpha) + 127) / 255) as u8;
        }
    }
    Ok(rgb)
}

fn encode(picture: &RgbImage) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, JPEG_QUALITY)
        .encode_image(picture)
        .map_err(|error| error.to_string())?;
    Ok(bytes)
}

fn unique_name() -> String {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0);
    let count = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("camera-picture-{millis}-{}-{count}.jpg", std::process::id())
}

fn write_new(destination: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|error| error.to_string())?;
    if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(destination);
        return Err(format!("Failed to save the picture: {error}"));
    }
    Ok(())
}

pub(crate) fn import_into_project(project: &Path, source: &Path) -> Result<String, String> {
    let bytes = encode(&normalize(source)?)?;
    let relative = format!("content/images/{}", unique_name());
    write_new(&project.join(&relative), &bytes)?;
    Ok(relative)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cap-gpui-camera-picture-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn large_transparent_pictures_shrink_and_flatten_onto_white() {
        let dir = temp_dir("normalize");
        let source = dir.join("wide.png");
        let mut image = image::RgbaImage::from_pixel(3000, 1500, image::Rgba([0, 0, 0, 0]));
        for x in 0..3000 {
            for y in 750..1500 {
                image.put_pixel(x, y, image::Rgba([200, 10, 10, 255]));
            }
        }
        image.save(&source).unwrap();
        let picture = normalize(&source).unwrap();
        assert_eq!(picture.dimensions(), (1024, 512));
        assert_eq!(picture.get_pixel(10, 10).0, [255, 255, 255]);
        let bottom = picture.get_pixel(10, 500).0;
        assert!(bottom[0] > 180 && bottom[1] < 40, "{bottom:?}");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn small_pictures_keep_their_size_and_each_import_gets_its_own_file() {
        let dir = temp_dir("project");
        let source = dir.join("me.jpg");
        image::RgbImage::from_pixel(64, 48, image::Rgb([30, 90, 160]))
            .save(&source)
            .unwrap();
        let project = dir.join("rec.cap");
        std::fs::create_dir_all(&project).unwrap();
        let relative = import_into_project(&project, &source).unwrap();
        assert!(relative.starts_with("content/images/camera-picture-"));
        let loaded = image::open(project.join(&relative)).unwrap();
        assert_eq!((loaded.width(), loaded.height()), (64, 48));
        let again = import_into_project(&project, &source).unwrap();
        assert_ne!(again, relative);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn unreadable_files_are_refused() {
        let dir = temp_dir("refuse");
        let source = dir.join("broken.png");
        std::fs::write(&source, b"not a picture").unwrap();
        assert!(normalize(&source).is_err());
        assert!(normalize(&dir.join("missing.png")).is_err());
        std::fs::remove_dir_all(dir).ok();
    }
}
