//! Call park: leave a call on hold music and take it back at any phone.
//!
//! - **Park**: transfer the call to `[proxy.call_park] park_code`. The other
//!   party hears hold music (the `park` application, in its own session).
//! - **Retrieve**: dial `retrieve_code` to get the call this extension parked,
//!   or else the one waiting longest; `<retrieve_code><extension>` takes the
//!   call that extension parked.
//! - A call nobody retrieves within `timeout_secs` rings the extension that
//!   parked it, and is parked again when that one does not answer.
//!
//! The parked session itself knows that it is parked, so there is no list
//! that could go stale. Retrieved calls meet the retrieving phone in a
//! two-party room, like a picked-up call (see [`crate::proxy::pickup`]).

use crate::call::app::park::ParkedCall;
use crate::call::domain::CallCommand;
use crate::config::CallParkConfig;
use crate::proxy::active_call_registry::{ActiveProxyCallRegistry, ActiveProxyCallStatus};
use crate::proxy::proxy_call::sip_session::SipSessionHandle;
use std::time::Duration;

/// How long a session may take to answer a request.
const REPLY_TIMEOUT: Duration = Duration::from_secs(2);

/// What a dialed number means for call park.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParkCode {
    Park,
    /// Retrieve a call, optionally only one parked by this extension.
    Retrieve(Option<String>),
}

pub fn parse_code(config: Option<&CallParkConfig>, user: &str) -> Option<ParkCode> {
    let config = config?;
    // Some phones percent-encode the star.
    let user = urlencoding::decode(user).ok()?;
    if !config.park_code.is_empty() && user == config.park_code {
        return Some(ParkCode::Park);
    }
    if config.retrieve_code.is_empty() {
        return None;
    }
    let extension = user.strip_prefix(config.retrieve_code.as_str())?;
    Some(ParkCode::Retrieve(
        (!extension.is_empty()).then(|| extension.to_string()),
    ))
}

/// Order parked calls by who should get them: with `wanted` only calls parked
/// by that extension, otherwise `requester`'s own first. Longest waiting
/// first within each group.
fn rank<T>(
    mut parked: Vec<(ParkedCall, T)>,
    wanted: Option<&str>,
    requester: Option<&str>,
) -> Vec<(ParkedCall, T)> {
    parked.retain(|(call, _)| wanted.is_none_or(|wanted| call.parked_by == wanted));
    parked.sort_by_key(|(call, _)| (Some(call.parked_by.as_str()) != requester, call.since));
    parked
}

/// Move the best matching parked call into `room`. Returns its session, or
/// why there is none.
pub async fn claim(
    registry: &ActiveProxyCallRegistry,
    wanted: Option<&str>,
    requester: Option<&str>,
    room: &str,
) -> Result<SipSessionHandle, String> {
    let handles = registry
        .list_recent(usize::MAX)
        .into_iter()
        .filter(|entry| entry.status == ActiveProxyCallStatus::Talking)
        .filter_map(|entry| registry.get_handle(&entry.session_id));
    let parked = futures::future::join_all(handles.map(|handle| async move {
        let (reply, answer) = tokio::sync::oneshot::channel();
        handle
            .send_command(CallCommand::QueryParkedCall { reply })
            .ok()?;
        let call = tokio::time::timeout(REPLY_TIMEOUT, answer)
            .await
            .ok()?
            .ok()??;
        Some((call, handle))
    }))
    .await
    .into_iter()
    .flatten()
    .collect();

    let mut last_error = "no call is parked".to_string();
    for (_, handle) in rank(parked, wanted, requester) {
        let (reply, answer) = tokio::sync::oneshot::channel();
        let command = CallCommand::RetrieveParkedCall {
            room: room.to_string(),
            reply,
        };
        if handle.send_command(command).is_err() {
            continue;
        }
        match answer.await {
            Ok(Ok(())) => return Ok(handle),
            Ok(Err(error)) => last_error = error,
            Err(_) => {}
        }
    }
    Err(last_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn codes_match_only_when_configured() {
        let config = CallParkConfig::default();
        let parse = |user| parse_code(Some(&config), user);
        assert_eq!(parse("*2"), Some(ParkCode::Park));
        assert_eq!(parse("*1"), Some(ParkCode::Retrieve(None)));
        assert_eq!(
            parse("*1201"),
            Some(ParkCode::Retrieve(Some("201".to_string())))
        );
        assert_eq!(parse("%2A2"), Some(ParkCode::Park));
        assert_eq!(parse("%2a1"), Some(ParkCode::Retrieve(None)));
        assert_eq!(parse("*2201"), None);
        assert_eq!(parse("201"), None);
        assert_eq!(parse_code(None, "*1"), None);

        let disabled = CallParkConfig {
            park_code: String::new(),
            retrieve_code: String::new(),
            ..Default::default()
        };
        assert_eq!(parse_code(Some(&disabled), "201"), None);
        assert_eq!(parse_code(Some(&disabled), ""), None);
    }

    #[test]
    fn own_parked_calls_come_first_then_the_longest_waiting() {
        let start = Instant::now();
        let call = |by: &str, secs| {
            let parked_by = by.to_string();
            let since = start + Duration::from_secs(secs);
            (ParkedCall { parked_by, since }, format!("{by}@{secs}"))
        };
        let parked = vec![call("201", 3), call("202", 1), call("203", 2)];
        let order = |wanted, requester| -> Vec<String> {
            rank(parked.clone(), wanted, requester)
                .into_iter()
                .map(|(_, name)| name)
                .collect()
        };
        assert_eq!(order(None, Some("201")), ["201@3", "202@1", "203@2"]);
        assert_eq!(order(None, Some("999")), ["202@1", "203@2", "201@3"]);
        assert_eq!(order(Some("203"), Some("201")), ["203@2"]);
        assert!(order(Some("999"), Some("201")).is_empty());
    }
}
