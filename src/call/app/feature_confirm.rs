//! Confirms a feature code (DND / call forwarding) to the caller: answer,
//! play a short tone, hang up. The change itself is applied before the app
//! starts (see `crate::proxy::feature_codes`).

use super::{AppAction, ApplicationContext, CallApp, CallAppType, CallController};
use async_trait::async_trait;
use std::time::Duration;

const DONE_TIMER: &str = "feature-confirm-done";
/// Upper bound for the confirmation, even if playback never reports back.
const MAX_CONFIRM: Duration = Duration::from_secs(5);
/// Pause before hanging up when there is no (usable) sound.
const SILENT_CONFIRM: Duration = Duration::from_millis(800);

pub struct FeatureConfirmApp {
    sound: Option<String>,
}

impl FeatureConfirmApp {
    pub fn new(sound: Option<String>) -> Self {
        Self {
            sound: sound.filter(|s| !s.trim().is_empty()),
        }
    }

    fn hangup() -> AppAction {
        AppAction::Hangup {
            reason: None,
            code: None,
        }
    }
}

#[async_trait]
impl CallApp for FeatureConfirmApp {
    fn app_type(&self) -> CallAppType {
        CallAppType::Custom
    }

    fn name(&self) -> &str {
        "feature_confirm"
    }

    async fn on_enter(
        &mut self,
        controller: &mut CallController,
        _context: &ApplicationContext,
    ) -> anyhow::Result<AppAction> {
        controller.answer().await?;
        let played = match self.sound.as_deref() {
            Some(sound) if std::path::Path::new(sound).is_file() => {
                controller.play_audio(sound, false).await.is_ok()
            }
            _ => false,
        };
        let wait = if played { MAX_CONFIRM } else { SILENT_CONFIRM };
        controller.set_timeout(DONE_TIMER, wait);
        Ok(AppAction::Continue)
    }

    async fn on_audio_complete(
        &mut self,
        _track_id: String,
        _controller: &mut CallController,
        _context: &ApplicationContext,
    ) -> anyhow::Result<AppAction> {
        Ok(Self::hangup())
    }

    async fn on_timeout(
        &mut self,
        timeout_id: String,
        _controller: &mut CallController,
        _context: &ApplicationContext,
    ) -> anyhow::Result<AppAction> {
        if timeout_id == DONE_TIMER {
            Ok(Self::hangup())
        } else {
            Ok(AppAction::Continue)
        }
    }
}
