use std::io::Cursor;

use anyhow::Context as _;
use rodio::{Decoder, OutputStream, Sink};

#[derive(Clone, Copy, Debug)]
pub enum AppSound {
    Notification,
}

impl AppSound {
    fn bytes(self) -> &'static [u8] {
        match self {
            Self::Notification => include_bytes!("../assets/sounds/action.ogg"),
        }
    }

    pub fn play(self) {
        if let Err(error) = std::thread::Builder::new()
            .name("app-sound".into())
            .spawn(move || {
                if let Err(error) = self.play_to_end() {
                    tracing::warn!(?self, %error, "App sound unavailable");
                }
            })
        {
            tracing::warn!(%error, "Could not start app sound playback");
        }
    }

    fn play_to_end(self) -> anyhow::Result<()> {
        let (_stream, handle) = open_output().context("opening audio output")?;
        let source = Decoder::new(Cursor::new(self.bytes())).context("decoding app sound")?;
        let sink = Sink::try_new(&handle).context("creating app sound sink")?;
        sink.append(source);
        sink.sleep_until_end();
        tracing::debug!(?self, "App sound played");
        Ok(())
    }
}

pub fn play_notification() {
    if crate::store::notification_sounds_enabled() {
        AppSound::Notification.play();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rodio::Source as _;

    const SOUNDS: [AppSound; 1] = [AppSound::Notification];

    #[test]
    fn tauri_sound_assets_decode_to_audible_pcm() {
        for sound in SOUNDS {
            let source = Decoder::new(Cursor::new(sound.bytes())).unwrap();
            let channels = source.channels();
            let rate = source.sample_rate();
            assert!(channels > 0);
            assert!(rate > 0);
            let samples: Vec<_> = source.collect();
            assert!(samples.iter().any(|sample| *sample != 0), "{sound:?}");
            let duration = samples.len() as f64 / f64::from(channels) / f64::from(rate);
            assert!((0.05..10.0).contains(&duration), "{sound:?}: {duration}");
        }
    }

    #[test]
    #[ignore = "plays the recording and notification cues through the default audio output"]
    fn native_app_sound_playback() {
        for sound in SOUNDS {
            sound.play_to_end().unwrap();
        }
    }
}

/// The default output, or on Linux the sound server's when ALSA's default
/// would open the sound card itself and take it from every other app.
pub(crate) fn open_output() -> Result<(OutputStream, rodio::OutputStreamHandle), rodio::StreamError>
{
    #[cfg(target_os = "linux")]
    if let Some(output) =
        sound_server_output_device().and_then(|device| OutputStream::try_from_device(&device).ok())
    {
        return Ok(output);
    }
    OutputStream::try_default()
}

/// The sound server's output, found once. rodio's cpal has no lookup by
/// name: its device list opens every PCM, a bare-card default among them,
/// which took the card from the sound server when the start cue looked it
/// up as a recording began. [`prepare_output`] finds it at launch instead.
#[cfg(target_os = "linux")]
static SOUND_SERVER_OUTPUT: std::sync::Mutex<Option<rodio::cpal::Device>> =
    std::sync::Mutex::new(None);

#[cfg(target_os = "linux")]
fn sound_server_output_device() -> Option<rodio::cpal::Device> {
    use rodio::cpal::traits::{DeviceTrait, HostTrait};

    let name = cap_recording::sources::screen_capture::sound_server_output()?;
    let mut found = SOUND_SERVER_OUTPUT.lock().ok()?;
    if found.is_none() {
        *found = rodio::cpal::default_host()
            .output_devices()
            .ok()?
            .find(|device| device.name().is_ok_and(|device_name| device_name == name));
    }
    found.clone()
}

/// Finds the output Cap's sounds play through before anything plays.
#[cfg(target_os = "linux")]
pub(crate) fn prepare_output() {
    if let Err(error) = std::thread::Builder::new()
        .name("app-sound-output".into())
        .spawn(|| {
            let _ = sound_server_output_device();
        })
    {
        tracing::warn!("could not look up the sound output early: {error}");
    }
}
