//! What the screen needs from the rest of MediaDeck: the video output, its sound, and the TV
//! on its HDMI port.

use crate::application::activities::DeviceControls;
use crate::application::screen::{ScreenHost, SoundHold, SoundPipe, Task, VideoOutput};
use crate::audio::app::App;
use crate::domain::screen::{self, TV_OWNER, TV_SESSION};
use std::sync::Arc;

pub struct Host {
    pub app: Arc<App>,
    pub controls: Arc<dyn DeviceControls>,
}

impl Host {
    fn device(&self) -> String {
        self.output().map(|o| o.device).unwrap_or_default()
    }
}

impl ScreenHost for Host {
    fn output(&self) -> Option<VideoOutput> {
        let cfg = self.app.cfg();
        let o = cfg.audio.video_output()?;
        let connector = crate::audio::hdmi::learned(&self.app, &o.device).map(|l| l.connector);
        Some(VideoOutput { device: o.device.clone(), name: o.name.clone(), connector })
    }

    fn take_sound(&self, sound: SoundPipe) -> Box<dyn SoundHold> {
        crate::audio::video_sound::take(&self.app, &self.device(), sound)
    }

    /// The sound reaches the TV's speakers the outputs' latency (and this output's delay)
    /// after the player sends it: the player sends it that much earlier.
    fn lip_sync_ms(&self) -> i32 {
        let cfg = self.app.cfg();
        cfg.audio.video_output().map_or(0, |o| o.lip_sync_ms - (cfg.audio.latency_ms + o.delay_ms) as i32)
    }

    fn tv(&self, on: bool) -> Task {
        let controls = self.controls.clone();
        let address =
            crate::audio::hdmi::learned_addresses(&self.app).get(&self.device()).and_then(|a| screen::parse_address(a));
        Box::pin(async move {
            let done = if on {
                let settings = screen::tv_settings(&controls.devices(), address);
                if settings.is_empty() {
                    return;
                }
                controls.start(TV_OWNER, TV_SESSION, &settings).await
            } else if controls.sessions(TV_OWNER).iter().any(|s| s == TV_SESSION) {
                controls.end(TV_OWNER, TV_SESSION, true).await
            } else {
                Ok(())
            };
            if let Err(e) = done {
                log::warn!("screen: TV {}: {e}", if on { "on" } else { "back" });
            }
        })
    }

    fn changed(&self) {
        self.app.notify();
    }
}
