//! Parked call: the caller hears hold music until a phone retrieves the call
//! (see [`crate::proxy::park`]) or the parking extension is rung again.

use crate::call::app::{
    AppAction, ApplicationContext, CallApp, CallAppType, CallController, ExitReason,
};
use crate::proxy::proxy_call::session_hooks::SessionExtensions;
use async_trait::async_trait;
use std::time::{Duration, Instant};

const RETURN_TIMER: &str = "park_return";

/// Session-extension entry of a call while it is parked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParkedCall {
    /// The extension that parked the call.
    pub parked_by: String,
    pub since: Instant,
}

pub struct ParkApp {
    parked_by: String,
    /// This app's entry in the session extensions while the call is parked.
    parked: Option<(SessionExtensions, ParkedCall)>,
}

impl ParkApp {
    pub fn new(parked_by: String) -> Self {
        Self {
            parked_by,
            parked: None,
        }
    }

    /// Remove this app's entry. `false` when it is already gone, or belongs
    /// to a later park of the same call.
    fn unpark(&mut self) -> bool {
        let Some((extensions, own)) = self.parked.take() else {
            return false;
        };
        let mut extensions = extensions.write();
        if extensions.get::<ParkedCall>() != Some(&own) {
            return false;
        }
        extensions.remove::<ParkedCall>();
        true
    }
}

#[async_trait]
impl CallApp for ParkApp {
    fn app_type(&self) -> CallAppType {
        CallAppType::Custom
    }

    fn name(&self) -> &str {
        "park"
    }

    async fn on_enter(
        &mut self,
        ctrl: &mut CallController,
        ctx: &ApplicationContext,
    ) -> anyhow::Result<AppAction> {
        let proxy = &ctx.config.proxy;
        let music = proxy
            .hold_music
            .as_deref()
            .unwrap_or(crate::call::DEFAULT_HOLD_AUDIO);
        ctrl.play_audio_with_options(music, None, true, false)
            .await?;
        let call = ParkedCall {
            parked_by: self.parked_by.clone(),
            since: Instant::now(),
        };
        ctx.session_extensions.write().insert(call.clone());
        self.parked = Some((ctx.session_extensions.clone(), call));
        let timeout = proxy.call_park.clone().unwrap_or_default().timeout_secs;
        if timeout > 0 {
            ctrl.set_timeout(RETURN_TIMER, Duration::from_secs(timeout));
        }
        Ok(AppAction::Continue)
    }

    async fn on_timeout(
        &mut self,
        timeout_id: String,
        ctrl: &mut CallController,
        _ctx: &ApplicationContext,
    ) -> anyhow::Result<AppAction> {
        // Taking the entry decides the race with a phone retrieving the call.
        if timeout_id != RETURN_TIMER || !self.unpark() {
            return Ok(AppAction::Continue);
        }
        ctrl.return_parked_call(self.parked_by.clone())?;
        Ok(AppAction::Exit)
    }

    async fn on_exit(&mut self, _reason: ExitReason) -> anyhow::Result<()> {
        self.unpark();
        Ok(())
    }
}
