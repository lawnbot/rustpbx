//! Emergency calls behind an outside line prefix, using the routes from
//! `docs/config/04-routing.md` verbatim: `0112` reaches the trunk as `112`,
//! while `112` stays an extension.

use crate::common::e2e_test_server::{E2eTestServer, E2eTestServerInject};
use crate::common::test_helpers::pcmu_sdp;
use crate::common::test_ua::{TestUa, TestUaConfig, TestUaEvent};
use crate::common::wait::wait_for_value;
use anyhow::Result;
use rsipstack::dialog::DialogId;
use rustpbx::call::SipUser;
use rustpbx::config::{MediaProxyMode, ProxyConfig};
use rustpbx::proxy::routing::{RejectConfig, RouteAction, RouteRule, TrunkConfig};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

const DOCS: &str = include_str!("../../docs/config/04-routing.md");
const DOCS_ZH: &str = include_str!("../../docs/config/04-routing_zh.md");

/// First line of the outside line and emergency routes in the docs.
const OUTBOUND: &str = "# Emergency calls need the outside line prefix";
const CHINA: &str = "# China: 0110 / 0119";
const USA: &str = "# USA: 911 and 9911";
/// First line of the routes for calls from the provider.
const INBOUND: &str = "# Calls from the provider to";

/// The TOML block that starts with the comment `first_line`.
fn documented_block(docs: &str, first_line: &str) -> String {
    let docs = docs.replace("\r\n", "\n");
    let start = docs.find(first_line).expect("documented routes");
    let block = &docs[start..];
    block[..block.find("```").expect("end of the TOML block")].to_string()
}

fn documented_routes(first_line: &str) -> Vec<RouteRule> {
    #[derive(serde::Deserialize)]
    struct Doc {
        proxy: Proxy,
    }
    #[derive(serde::Deserialize)]
    struct Proxy {
        routes: Vec<RouteRule>,
    }
    let doc: Doc =
        toml::from_str(&documented_block(DOCS, first_line)).expect("documented routes parse");
    doc.proxy.routes
}

/// The German routes with the `emergency` route replaced, as documented.
fn china_routes() -> Vec<RouteRule> {
    let mut routes = documented_routes(OUTBOUND);
    routes.retain(|route| route.name != "emergency");
    routes.extend(documented_routes(CHINA));
    // The server sorts by priority, the matcher itself does not.
    routes.sort_by_key(|route| std::cmp::Reverse(route.priority));
    routes
}

fn user(id: u64, name: &str, password: &str) -> SipUser {
    SipUser {
        id,
        username: name.to_string(),
        password: Some(password.to_string()),
        enabled: true,
        realm: Some("127.0.0.1".to_string()),
        voicemail_disabled: true,
        ..Default::default()
    }
}

struct Setup {
    server: E2eTestServer,
    /// Bare UA standing in for the provider behind `pstn-trunk`.
    carrier: Arc<TestUa>,
    alice: Arc<TestUa>,
}

impl Setup {
    /// alice (and extension 112 when `with_extension`) on a PBX that runs the
    /// documented routes after `extra`.
    async fn start(with_extension: bool, extra: Vec<RouteRule>) -> Result<Self> {
        Self::start_with(documented_routes(OUTBOUND), with_extension, extra).await
    }

    async fn start_with(
        outbound: Vec<RouteRule>,
        with_extension: bool,
        extra: Vec<RouteRule>,
    ) -> Result<Self> {
        Self::build(outbound, with_extension, extra, false).await
    }

    /// Like `start`, with `[proxy.emergency]` enabled for the default numbers
    /// and the carrier as `emergency_trunk`.
    async fn start_with_emergency_check(with_extension: bool) -> Result<Self> {
        Self::build(documented_routes(OUTBOUND), with_extension, vec![], true).await
    }

    async fn build(
        outbound: Vec<RouteRule>,
        with_extension: bool,
        extra: Vec<RouteRule>,
        emergency_check: bool,
    ) -> Result<Self> {
        let carrier_port = portpicker::pick_unused_port().expect("free port");
        let mut config = ProxyConfig {
            media_proxy: MediaProxyMode::All,
            acl_rules: Some(vec!["allow all".to_string()]),
            ..Default::default()
        };
        if emergency_check {
            let emergency =
                format!("enabled = true\nemergency_trunk = \"sip:112@127.0.0.1:{carrier_port}\"");
            config.emergency = Some(toml::from_str(&emergency)?);
        }
        config.trunks.insert(
            "pstn-trunk".to_string(),
            TrunkConfig {
                dest: format!("127.0.0.1:{carrier_port}"),
                // With the port: alice dials from the same address.
                inbound_hosts: vec![format!("127.0.0.1:{carrier_port}")],
                ..Default::default()
            },
        );
        // Lowest priority first: the order in the file must not matter.
        let mut routes = extra;
        routes.extend(outbound.into_iter().rev());
        routes.extend(documented_routes(INBOUND).into_iter().rev());
        config.routes = Some(routes);

        let mut users = vec![user(1, "alice", "password123")];
        if with_extension {
            users.push(user(2, "112", "password"));
        }
        let server = E2eTestServer::start_with_inject(
            config,
            E2eTestServerInject {
                users,
                // Identifies the carrier as `pstn-trunk`.
                register_acl: true,
                ..Default::default()
            },
        )
        .await?;

        let mut carrier = TestUa::new(TestUaConfig {
            webrtc: false,
            username: "carrier".to_string(),
            password: String::new(),
            realm: "127.0.0.1".to_string(),
            local_port: carrier_port,
            proxy_addr: server.proxy_addr,
        });
        carrier.start().await?;
        let alice = Arc::new(server.create_ua("alice").await?);
        Ok(Self {
            server,
            carrier: Arc::new(carrier),
            alice,
        })
    }

    /// alice dials `number`, `callee` answers. Returns the number in the To
    /// header `callee` received.
    async fn answered_call(&self, number: &str, callee: &TestUa) -> Result<String> {
        self.answered_call_from(&self.alice, number, callee).await
    }

    async fn answered_call_from(
        &self,
        caller: &Arc<TestUa>,
        number: &str,
        callee: &TestUa,
    ) -> Result<String> {
        let dialling = caller.clone();
        let dialled = number.to_string();
        let call = rustpbx::utils::spawn(async move {
            dialling
                .make_call(&dialled, Some(pcmu_sdp("127.0.0.1", 40000)))
                .await
        });
        let id = incoming(callee)
            .await
            .ok_or_else(|| anyhow::anyhow!("{number}: the callee never got the INVITE"))?;
        callee
            .answer_call(&id, Some(pcmu_sdp("127.0.0.1", 40010)))
            .await?;
        let caller_id = call.await??;
        let to = callee
            .incoming_invite_header(&id, "To")
            .await
            .expect("To header");
        caller.hangup(&caller_id).await.ok();
        let (_, rest) = to.split_once("sip:").expect("SIP URI in To");
        Ok(rest.split('@').next().unwrap_or_default().to_string())
    }

    async fn carrier_was_called(&self) -> Result<bool> {
        Ok(received_invite(&self.carrier).await?.is_some())
    }
}

/// Dialog of an INVITE that reached `ua` since the last call. The UA reports its
/// own outgoing calls as `IncomingCall` too; those have no stored headers.
async fn received_invite(ua: &TestUa) -> Result<Option<DialogId>> {
    for event in ua.process_dialog_events().await? {
        if let TestUaEvent::IncomingCall(id, _) = event
            && ua.incoming_invite_header(&id, "To").await.is_some()
        {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

async fn incoming(ua: &TestUa) -> Option<DialogId> {
    wait_for_value(Duration::from_secs(5), || async {
        received_invite(ua).await.ok().flatten()
    })
    .await
    .ok()
}

#[test]
fn both_languages_document_the_same_routes() {
    for block in [OUTBOUND, CHINA, USA, INBOUND] {
        assert_eq!(
            documented_block(DOCS, block),
            documented_block(DOCS_ZH, block)
        );
    }
}

#[tokio::test]
async fn prefixed_emergency_number_reaches_the_trunk_without_prefix() -> Result<()> {
    let setup = Setup::start(true, vec![]).await?;
    assert_eq!(setup.answered_call("0112", &setup.carrier).await?, "112");
    assert_eq!(setup.answered_call("0110", &setup.carrier).await?, "110");
    setup.server.stop();
    Ok(())
}

#[tokio::test]
async fn bare_number_rings_the_extension() -> Result<()> {
    let setup = Setup::start(true, vec![]).await?;
    let extension = setup.server.create_ua("112").await?;
    assert_eq!(setup.answered_call("112", &extension).await?, "112");
    assert!(!setup.carrier_was_called().await?, "112 must stay internal");
    setup.server.stop();
    Ok(())
}

#[tokio::test]
async fn bare_number_without_extension_fails_and_never_reaches_the_trunk() -> Result<()> {
    let setup = Setup::start(false, vec![]).await?;
    let call = setup
        .alice
        .make_call("112", Some(pcmu_sdp("127.0.0.1", 40000)))
        .await;
    assert!(call.is_err(), "nobody owns 112, got {call:?}");
    assert!(!setup.carrier_was_called().await?);
    setup.server.stop();
    Ok(())
}

#[tokio::test]
async fn outside_number_containing_112_is_an_ordinary_call() -> Result<()> {
    let setup = Setup::start(true, vec![]).await?;
    assert_eq!(
        setup.answered_call("003023125112", &setup.carrier).await?,
        "03023125112"
    );
    setup.server.stop();
    Ok(())
}

/// A rule that bars all outside calls must not bar the emergency number.
#[tokio::test]
async fn barring_route_does_not_stop_emergency_calls() -> Result<()> {
    let bar_outside: RouteRule = RouteRule {
        name: "bar-outside".to_string(),
        priority: 500,
        match_conditions: rustpbx::proxy::routing::MatchConditions {
            to_user: Some("^0".to_string()),
            ..Default::default()
        },
        action: RouteAction {
            action: Some("reject".to_string()),
            reject: Some(RejectConfig {
                code: 403,
                reason: None,
                headers: HashMap::new(),
            }),
            ..Default::default()
        },
        ..Default::default()
    };
    let setup = Setup::start(true, vec![bar_outside]).await?;

    let barred = setup
        .alice
        .make_call("003023125112", Some(pcmu_sdp("127.0.0.1", 40000)))
        .await;
    assert!(barred.is_err(), "outside calls are barred, got {barred:?}");
    assert!(!setup.carrier_was_called().await?);

    assert_eq!(setup.answered_call("0112", &setup.carrier).await?, "112");
    setup.server.stop();
    Ok(())
}

#[tokio::test]
async fn call_from_the_provider_rings_the_extension_in_every_number_format() -> Result<()> {
    let setup = Setup::start(true, vec![]).await?;
    let extension = setup.server.create_ua("112").await?;
    for number in ["03023125112", "+493023125112", "00493023125112"] {
        let to = setup
            .answered_call_from(&setup.carrier, number, &extension)
            .await?;
        assert_eq!(to, "112", "called {number}");
    }
    assert!(!setup.carrier_was_called().await?);
    setup.server.stop();
    Ok(())
}

/// With `[proxy.emergency]`, `112` from a phone goes to `emergency_trunk`, but
/// `112` from the provider never goes back out.
#[tokio::test]
async fn emergency_check_ignores_calls_from_the_provider() -> Result<()> {
    let setup = Setup::start_with_emergency_check(false).await?;
    assert_eq!(setup.answered_call("112", &setup.carrier).await?, "112");

    let call = setup
        .carrier
        .make_call("112", Some(pcmu_sdp("127.0.0.1", 40000)))
        .await;
    assert!(call.is_err(), "got {call:?}");
    assert!(!setup.carrier_was_called().await?, "112 went back out");
    setup.server.stop();
    Ok(())
}

/// `outside-line` matches these numbers too; they must not go back out.
#[tokio::test]
async fn unknown_number_from_the_provider_never_goes_back_out() -> Result<()> {
    let setup = Setup::start(true, vec![]).await?;
    for number in ["030099999112", "00493023125011", "03023125999", "+49300112"] {
        let call = setup
            .carrier
            .make_call(number, Some(pcmu_sdp("127.0.0.1", 40000)))
            .await;
        assert!(call.is_err(), "called {number}, got {call:?}");
        assert!(!setup.carrier_was_called().await?, "{number} went back out");
    }
    // The same number dialled by a phone is an ordinary outside call.
    assert_eq!(
        setup.answered_call("0030099999112", &setup.carrier).await?,
        "030099999112"
    );
    setup.server.stop();
    Ok(())
}

/// Route and number on the trunk that the route matcher itself gives `dialled`.
async fn matched(routes: &Vec<RouteRule>, dialled: &str) -> Result<Option<(String, String)>> {
    use rsipstack::dialog::invitation::InviteOption;
    use rustpbx::call::{DialDirection, MatchedRoute, RoutingState};
    use rustpbx::config::RouteResult;
    use rustpbx::proxy::routing::matcher::match_invite;

    let trunks = HashMap::from([(
        "pstn-trunk".to_string(),
        TrunkConfig {
            dest: "sip:sbc.example.com".to_string(),
            ..Default::default()
        },
    )]);
    let uri: rsipstack::sip::Uri = format!("sip:{dialled}@pbx.example.com").parse()?;
    let option = InviteOption {
        caller: "sip:135@pbx.example.com".parse()?,
        callee: uri.clone(),
        ..Default::default()
    };
    let origin = rsipstack::sip::Request {
        method: rsipstack::sip::Method::Invite,
        uri,
        version: rsipstack::sip::Version::V2,
        headers: Default::default(),
        body: vec![],
    };
    let result = match_invite(
        Some(&trunks),
        Some(&routes),
        None,
        option,
        &origin,
        None,
        Arc::new(RoutingState::new()),
        &DialDirection::Outbound,
    )
    .await?;
    let actual = match &result {
        RouteResult::Forward(targets) => {
            let target = targets.first().expect("one target");
            let route = target
                .hints
                .as_ref()
                .and_then(|hints| hints.extensions.get::<MatchedRoute>())
                .expect("matched route");
            Some((
                route.name.clone(),
                target.option.callee.user().unwrap_or_default().to_string(),
            ))
        }
        RouteResult::NotHandled(..) => None,
        _ => panic!("{dialled}: unexpected route result"),
    };
    Ok(actual)
}

async fn check_dial_plan(
    routes: Vec<RouteRule>,
    rows: &[(&str, Option<(&str, &str)>)],
) -> Result<()> {
    for (dialled, expected) in rows {
        let expected = expected.map(|(route, to)| (route.to_string(), to.to_string()));
        assert_eq!(
            matched(&routes, dialled).await?,
            expected,
            "dialled {dialled}"
        );
    }
    Ok(())
}

const fn emergency(to: &str) -> Option<(&str, &str)> {
    Some(("emergency", to))
}

const fn outside(to: &str) -> Option<(&str, &str)> {
    Some(("outside-line", to))
}

#[tokio::test]
async fn dial_plan_germany() -> Result<()> {
    let rows = [
        ("0110", emergency("110")),
        ("0112", emergency("112")),
        ("110", None),
        ("112", None),
        ("119", None),
        ("6120", None),
        ("6112", None),
        ("1120", None),
        ("+49112", None),
        ("0", None),
        ("00112", outside("0112")),
        ("01120", outside("1120")),
        ("01123", outside("1123")),
        ("003023125112", outside("03023125112")),
        ("003023125911", outside("03023125911")),
    ];
    check_dial_plan(documented_routes(OUTBOUND), &rows).await
}

/// The documented alternative without an extension 112: both `112` and `0112`
/// are emergency calls.
#[tokio::test]
async fn dial_plan_germany_with_direct_emergency_numbers() -> Result<()> {
    const DIRECT: &str = "^0?(110|112)$";
    assert!(DOCS.contains(DIRECT) && DOCS_ZH.contains(DIRECT));
    let mut routes = documented_routes(OUTBOUND);
    for route in routes.iter_mut().filter(|route| route.name == "emergency") {
        route.match_conditions.to_user = Some(DIRECT.to_string());
    }
    let rows = [
        ("110", emergency("110")),
        ("112", emergency("112")),
        ("0110", emergency("110")),
        ("0112", emergency("112")),
        ("119", None),
        ("6112", None),
        ("1120", None),
        ("00112", outside("0112")),
        ("01120", outside("1120")),
        ("003023125112", outside("03023125112")),
    ];
    check_dial_plan(routes, &rows).await
}

#[tokio::test]
async fn dial_plan_china() -> Result<()> {
    let rows = [
        ("0110", emergency("110")),
        ("0119", emergency("119")),
        ("0120", emergency("120")),
        ("0122", emergency("122")),
        ("110", None),
        ("119", None),
        ("120", None),
        ("122", None),
        ("6119", None),
        ("+86119", None),
        ("0112", outside("112")),
        ("01190", outside("1190")),
        ("001012012245", outside("01012012245")),
    ];
    check_dial_plan(china_routes(), &rows).await
}

#[tokio::test]
async fn dial_plan_usa() -> Result<()> {
    let rows = [
        ("911", emergency("911")),
        ("9911", emergency("911")),
        ("6911", None),
        ("1911", None),
        ("+1911", None),
        ("+19115550100", None),
        ("9110", outside("110")),
        ("99110", outside("9110")),
        ("919115550100", outside("19115550100")),
        ("912129110100", outside("12129110100")),
    ];
    check_dial_plan(documented_routes(USA), &rows).await
}

#[tokio::test]
async fn china_emergency_numbers_reach_the_trunk() -> Result<()> {
    let setup = Setup::start_with(china_routes(), false, vec![]).await?;
    for number in ["110", "119", "120", "122"] {
        let to = setup
            .answered_call(&format!("0{number}"), &setup.carrier)
            .await?;
        assert_eq!(to, number);
    }
    setup.server.stop();
    Ok(())
}

/// Kari's Law: 911 must work without the outside line prefix.
#[tokio::test]
async fn usa_911_reaches_the_trunk_with_and_without_prefix() -> Result<()> {
    let setup = Setup::start_with(documented_routes(USA), false, vec![]).await?;
    for dialled in ["911", "9911"] {
        let to = setup.answered_call(dialled, &setup.carrier).await?;
        assert_eq!(to, "911", "dialled {dialled}");
    }
    setup.server.stop();
    Ok(())
}
