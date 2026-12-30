//! Session side of call park (see [`crate::proxy::park`]).

use super::prelude::*;
use super::session::SipSession;
use crate::call::app::park::ParkedCall;
use crate::call::domain::ReturnAppSpec;
use rsipstack::dialog::invite_dialog::InviteDialog;

const APP: &str = "park";

fn park_params(parked_by: &str) -> serde_json::Value {
    serde_json::json!({ "parked_by": parked_by })
}

impl SipSession {
    /// The `park:` target when `dialog`'s phone transfers its call to the
    /// park code. Only local extensions park calls.
    pub(super) async fn park_target(&self, dialog: &InviteDialog, target: &str) -> Option<String> {
        use crate::proxy::park::{ParkCode, parse_code};
        let config = self.server.proxy_config.load_full();
        let user = Self::uri_user_part(target)?;
        if parse_code(config.call_park.as_ref(), &user) != Some(ParkCode::Park) {
            return None;
        }
        let snapshot = dialog.snapshot();
        let party = if snapshot.role == rsipstack::transaction::key::TransactionRole::Client {
            snapshot.to.uri
        } else {
            snapshot.from.uri
        };
        let extension = party.user()?.to_string();
        let realm = config.select_realm(&party.host().to_string());
        match self
            .server
            .user_backend
            .get_user(&extension, Some(&realm), None)
            .await
        {
            Ok(Some(_)) => Some(format!("park:{extension}")),
            _ => {
                warn!(session_id = %self.id, %extension, "Call park: only local extensions can park a call");
                None
            }
        }
    }

    pub(super) async fn start_park_app(&mut self, parked_by: &str) -> Result<()> {
        let label = format!("call parked by {parked_by}");
        self.ensure_app_running(APP, Some(park_params(parked_by)), &label)
            .await
    }

    pub(super) fn parked_call(&self) -> Option<ParkedCall> {
        self.extensions.read().get::<ParkedCall>().cloned()
    }

    /// The leg the park application serves: the callee when the caller parked.
    fn parked_leg(&self) -> LegId {
        let leg = self.app_media_leg.read().clone();
        leg.unwrap_or_else(|| LegId::from("caller"))
    }

    /// Leave the hold music and join `room` with the parked party.
    pub(super) async fn retrieve_parked_call(&mut self, room: &str) -> Result<()> {
        // Taking the entry decides the race with the return timer.
        let parked = self.extensions.write().remove::<ParkedCall>();
        let parked = parked.ok_or_else(|| anyhow!("the call is no longer parked"))?;
        let leg = self.parked_leg();
        self.app_runtime
            .stop_app(Some("parked call retrieved".to_string()))
            .await
            .ok();
        let joined = match self.prepare_conference_leg(&leg).await {
            Ok(()) => self.handle_join_mixer_leg(room.to_string(), leg).await,
            Err(error) => Err(error),
        };
        if let Err(error) = &joined {
            warn!(session_id = %self.id, %room, %error, "Call park: retrieving failed; parking again");
            self.start_park_app(&parked.parked_by).await?;
        }
        joined
    }

    /// Ring the extension that parked the call.
    pub(super) async fn return_parked_call(&mut self, extension: &str) -> Result<()> {
        info!(session_id = %self.id, %extension, "Parked call not retrieved; ringing the parking extension");
        self.meta.transfer_return_app = Some(ReturnAppSpec {
            app_name: APP.to_string(),
            params: park_params(extension),
        });
        let realm = self.server.proxy_config.load().select_realm("");
        let target = crate::call::build_sip_uri(extension, &realm);
        self.hand_off_leg_to_sip_target(self.parked_leg(), &target)
            .await
    }

    /// The returned call was answered: a later hangup must end it instead of
    /// parking it again.
    pub(super) fn forget_park_return(&mut self) {
        if self
            .meta
            .transfer_return_app
            .as_ref()
            .is_some_and(|spec| spec.app_name == APP)
        {
            self.meta.transfer_return_app = None;
        }
    }
}
