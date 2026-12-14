//! Feature-key synchronization (`Event: as-feature-event`).
//!
//! Desk phones (Yealink, Polycom, Snom, Grandstream, …) can mirror their
//! own DND and call-forward keys with the PBX: the phone SUBSCRIBEs to
//! `as-feature-event` for its own line, the PBX NOTIFYs the current state
//! (`DoNotDisturbEvent`, `ForwardingEvent`, ECMA-323 CSTA XML), and a key
//! press arrives as a SUBSCRIBE carrying `SetDoNotDisturb` /
//! `SetForwarding`. Changes made elsewhere (feature codes, console) are
//! pushed to every subscribed phone of the extension.
//!
//! This module holds the subscriptions and the XML; the SIP side lives in
//! the presence module, the state in [`crate::proxy::feature_codes`].

use crate::proxy::feature_codes::{FeatureState, ForwardKind};
use parking_lot::RwLock;
use rsipstack::dialog::DialogId;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

pub const EVENT: &str = "as-feature-event";
pub const CONTENT_TYPE: &str = "application/x-as-feature-event+xml";
const NS: &str = "http://www.ecma-international.org/standards/ecma-323/csta/ed3";
/// Seconds per ring when translating `ringCount` to the no-answer timeout.
pub const SECS_PER_RING: i32 = 6;

#[derive(Clone, Debug)]
pub struct FeatureSubscriber {
    pub dialog_id: DialogId,
    pub expires: Instant,
}

/// Live `as-feature-event` subscriptions, keyed by extension.
#[derive(Clone, Default)]
pub struct FeatureEventHub {
    subscribers: Arc<RwLock<HashMap<String, Vec<FeatureSubscriber>>>>,
    notify_tx: Arc<RwLock<Option<tokio::sync::mpsc::Sender<String>>>>,
}

impl FeatureEventHub {
    pub fn add(&self, user: &str, sub: FeatureSubscriber) {
        let mut map = self.subscribers.write();
        let subs = map.entry(user.to_string()).or_default();
        subs.retain(|s| s.dialog_id != sub.dialog_id);
        subs.push(sub);
    }

    pub fn subscribers(&self, user: &str) -> Vec<FeatureSubscriber> {
        let now = Instant::now();
        self.subscribers
            .read()
            .get(user)
            .map(|subs| subs.iter().filter(|s| s.expires > now).cloned().collect())
            .unwrap_or_default()
    }

    pub fn remove_by_dialog(&self, dialog_id: &DialogId) -> bool {
        let mut removed = false;
        self.subscribers.write().retain(|_, subs| {
            let before = subs.len();
            subs.retain(|s| &s.dialog_id != dialog_id);
            removed |= subs.len() != before;
            !subs.is_empty()
        });
        removed
    }

    pub fn cleanup_expired(&self) -> Vec<DialogId> {
        let now = Instant::now();
        let mut expired = Vec::new();
        self.subscribers.write().retain(|_, subs| {
            subs.retain(|s| {
                let live = s.expires > now;
                if !live {
                    expired.push(s.dialog_id.clone());
                }
                live
            });
            !subs.is_empty()
        });
        expired
    }

    pub fn len(&self) -> usize {
        self.subscribers.read().values().map(Vec::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn set_notify_tx(&self, tx: tokio::sync::mpsc::Sender<String>) {
        *self.notify_tx.write() = Some(tx);
    }

    pub fn clear_notify_tx(&self) {
        *self.notify_tx.write() = None;
    }

    /// Ask the presence module to push the current state of `user` to its
    /// subscribed phones. Never blocks; a full queue drops the push (the
    /// next change or refresh resends the whole state).
    pub fn notify_changed(&self, user: &str) {
        let has_subscribers = self
            .subscribers
            .read()
            .get(user)
            .is_some_and(|s| !s.is_empty());
        if !has_subscribers {
            return;
        }
        if let Some(tx) = self.notify_tx.read().as_ref()
            && tx.try_send(user.to_string()).is_err()
        {
            tracing::warn!(user, "as-feature-event: notify queue full, push dropped");
        }
    }
}

/// Whether `request` is a SUBSCRIBE for this event package.
pub fn is_feature_subscribe(request: &rsipstack::sip::Request) -> bool {
    request.method == rsipstack::sip::Method::Subscribe
        && request.headers.iter().any(|h| {
            matches!(h, rsipstack::sip::Header::Event(event)
                if event.value().to_ascii_lowercase().starts_with(EVENT))
        })
}

/// RFC 6665 §4.2.2: 481 and 408 to a NOTIFY end the subscription.
pub fn response_ends_subscription(code: &rsipstack::sip::StatusCode) -> bool {
    matches!(
        code,
        rsipstack::sip::StatusCode::CallTransactionDoesNotExist
            | rsipstack::sip::StatusCode::RequestTimeout
    )
}

/// A key press reported by the phone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetRequest {
    Dnd(bool),
    Forward {
        kind: ForwardKind,
        on: bool,
        target: Option<String>,
        ring_count: Option<u32>,
    },
}

pub fn kind_name(kind: ForwardKind) -> &'static str {
    match kind {
        ForwardKind::Always => "forwardImmediate",
        ForwardKind::Busy => "forwardBusy",
        ForwardKind::NoAnswer => "forwardNoAns",
    }
}

fn kind_from_name(name: &str) -> Option<ForwardKind> {
    match name.trim() {
        "forwardImmediate" => Some(ForwardKind::Always),
        "forwardBusy" => Some(ForwardKind::Busy),
        "forwardNoAns" => Some(ForwardKind::NoAnswer),
        _ => None,
    }
}

/// Text of the first `<tag>` (any namespace prefix) inside `xml`.
fn tag_text<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let re = regex::Regex::new(&format!(
        r"<(?:[A-Za-z0-9_]+:)?{tag}(?:\s[^>]*)?>([^<]*)</(?:[A-Za-z0-9_]+:)?{tag}\s*>"
    ))
    .ok()?;
    re.captures(xml)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim())
}

fn has_element(xml: &str, tag: &str) -> bool {
    regex::Regex::new(&format!(r"<(?:[A-Za-z0-9_]+:)?{tag}[\s>/]"))
        .map(|re| re.is_match(xml))
        .unwrap_or(false)
}

fn parse_bool(value: Option<&str>) -> Option<bool> {
    match value?.trim().to_ascii_lowercase().as_str() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

/// Parse the `Set*` request a phone sends in a SUBSCRIBE body. Unknown or
/// malformed bodies yield `None` (the SUBSCRIBE is then a plain refresh).
pub fn parse_request(body: &str) -> Option<SetRequest> {
    if has_element(body, "SetDoNotDisturb") {
        return parse_bool(tag_text(body, "doNotDisturbOn")).map(SetRequest::Dnd);
    }
    if has_element(body, "SetForwarding") {
        let kind = kind_from_name(tag_text(body, "forwardingType")?)?;
        let on = parse_bool(tag_text(body, "activateForward"))?;
        let target = tag_text(body, "forwardDN")
            .filter(|t| !t.is_empty())
            .map(str::to_string);
        let ring_count = tag_text(body, "ringCount").and_then(|r| r.parse().ok());
        return Some(SetRequest::Forward {
            kind,
            on,
            target,
            ring_count,
        });
    }
    None
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub fn render_dnd(device: &str, on: bool) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<DoNotDisturbEvent xmlns=\"{NS}\">\n  <device>{}</device>\n  <doNotDisturbOn>{on}</doNotDisturbOn>\n</DoNotDisturbEvent>\n",
        xml_escape(device)
    )
}

pub fn render_forward(device: &str, kind: ForwardKind, state: &FeatureState) -> String {
    let target = state.forward_to(kind);
    let mut body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ForwardingEvent xmlns=\"{NS}\">\n  <device>{}</device>\n  <forwardingType>{}</forwardingType>\n  <forwardStatus>{}</forwardStatus>\n  <forwardTo>{}</forwardTo>\n",
        xml_escape(device),
        kind_name(kind),
        target.is_some(),
        xml_escape(target.unwrap_or("")),
    );
    if kind == ForwardKind::NoAnswer {
        let rings = state
            .no_answer_secs
            .map(|secs| (secs / SECS_PER_RING).max(1))
            .unwrap_or(3);
        body.push_str(&format!("  <ringCount>{rings}</ringCount>\n"));
    }
    body.push_str("</ForwardingEvent>\n");
    body
}

/// Every body describing `state`: DND first, then the three forwardings.
pub fn render_all(device: &str, state: &FeatureState) -> Vec<String> {
    let mut bodies = vec![render_dnd(device, state.dnd)];
    bodies.extend(
        ForwardKind::ALL
            .iter()
            .map(|kind| render_forward(device, *kind, state)),
    );
    bodies
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_set_do_not_disturb() {
        let body = r#"<?xml version="1.0" encoding="ISO-8859-1"?>
<SetDoNotDisturb xmlns="http://www.ecma-international.org/standards/ecma-323/csta/ed3">
  <device>1001</device>
  <doNotDisturbOn>true</doNotDisturbOn>
</SetDoNotDisturb>"#;
        assert_eq!(parse_request(body), Some(SetRequest::Dnd(true)));
    }

    #[test]
    fn parses_set_forwarding_with_prefix_and_ring_count() {
        let body = r#"<x:SetForwarding xmlns:x="http://www.ecma-international.org/standards/ecma-323/csta/ed3">
  <x:device>1001</x:device>
  <x:forwardingType>forwardNoAns</x:forwardingType>
  <x:activateForward>true</x:activateForward>
  <x:forwardDN>1002</x:forwardDN>
  <x:ringCount>4</x:ringCount>
</x:SetForwarding>"#;
        assert_eq!(
            parse_request(body),
            Some(SetRequest::Forward {
                kind: ForwardKind::NoAnswer,
                on: true,
                target: Some("1002".to_string()),
                ring_count: Some(4),
            })
        );
    }

    #[test]
    fn parses_forwarding_off_without_target() {
        let body = "<SetForwarding><device>1001</device><forwardingType>forwardImmediate</forwardingType><activateForward>false</activateForward><forwardDN></forwardDN></SetForwarding>";
        assert_eq!(
            parse_request(body),
            Some(SetRequest::Forward {
                kind: ForwardKind::Always,
                on: false,
                target: None,
                ring_count: None,
            })
        );
    }

    #[test]
    fn garbage_is_no_request() {
        assert_eq!(parse_request(""), None);
        assert_eq!(
            parse_request(
                "<SetDoNotDisturb><doNotDisturbOn>maybe</doNotDisturbOn></SetDoNotDisturb>"
            ),
            None
        );
        assert_eq!(
            parse_request(
                "<SetForwarding><forwardingType>forwardSometimes</forwardingType><activateForward>true</activateForward></SetForwarding>"
            ),
            None
        );
    }

    #[test]
    fn renders_state_for_every_key() {
        let state = FeatureState {
            dnd: true,
            forward: Some((ForwardKind::Busy, "1002".to_string())),
            no_answer_secs: Some(20),
        };
        let bodies = render_all("1001", &state);
        assert_eq!(bodies.len(), 4);
        assert!(bodies[0].contains("<DoNotDisturbEvent"));
        assert!(bodies[0].contains("<doNotDisturbOn>true</doNotDisturbOn>"));
        assert!(bodies[1].contains("<forwardingType>forwardImmediate</forwardingType>"));
        assert!(bodies[1].contains("<forwardStatus>false</forwardStatus>"));
        assert!(bodies[2].contains("<forwardingType>forwardBusy</forwardingType>"));
        assert!(bodies[2].contains("<forwardStatus>true</forwardStatus>"));
        assert!(bodies[2].contains("<forwardTo>1002</forwardTo>"));
        assert!(bodies[3].contains("<ringCount>3</ringCount>"));
    }

    #[test]
    fn hub_tracks_subscriptions_per_extension() {
        let hub = FeatureEventHub::default();
        let id = DialogId {
            call_id: "c1".into(),
            local_tag: "a".into(),
            remote_tag: "b".into(),
        };
        hub.add(
            "1001",
            FeatureSubscriber {
                dialog_id: id.clone(),
                expires: Instant::now() + std::time::Duration::from_secs(60),
            },
        );
        assert_eq!(hub.subscribers("1001").len(), 1);
        assert!(hub.subscribers("1002").is_empty());
        assert!(hub.remove_by_dialog(&id));
        assert!(hub.is_empty());
    }
}
