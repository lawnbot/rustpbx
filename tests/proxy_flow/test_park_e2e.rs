//! Call park (`[proxy.call_park]`): a phone transfers its call to the park
//! code, the other party hears hold music, and any phone takes the call back
//! with the retrieve code. Both sides of a call can park it.

use anyhow::Result;
use rsipstack::dialog::DialogId;
use rustpbx::config::{CallParkConfig, MediaProxyMode, RtpConfig};
use rustpbx::media::wav_reader::{SampleFormat, WavSpec, WavWriter};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

use crate::common::audio_analysis::{dominant_frequency, mulaw_payload_to_samples, rms};
use crate::common::e2e_test_server::{E2eTestServer, E2eTestServerInject};
use crate::common::rtp_utils::{RtpEndpoint, extract_media_endpoint};
use crate::common::test_helpers::{make_sdp, standard_test_users, test_proxy_config};
use crate::common::test_ua::{TestUa, TestUaEvent};
use crate::common::wait::{wait_for_value, wait_until};

const MUSIC_HZ: f64 = 1000.0;
const VOICE_HZ: f64 = 440.0;

/// 200 ms of a tone as PCMU, one payload per 20 ms.
fn voice() -> Vec<Vec<u8>> {
    let samples: Vec<i16> = tone(VOICE_HZ, 1600).collect();
    samples
        .chunks(160)
        .map(|frame| frame.iter().map(|&s| linear_to_mulaw(s)).collect())
        .collect()
}

fn tone(hz: f64, samples: usize) -> impl Iterator<Item = i16> {
    let step = 2.0 * std::f64::consts::PI * hz / 8000.0;
    (0..samples).map(move |i| ((i as f64 * step).sin() * 8000.0) as i16)
}

fn linear_to_mulaw(sample: i16) -> u8 {
    let sign = if sample < 0 { 0x80u8 } else { 0 };
    let magnitude = (sample as i32).abs().min(32635) + 0x84;
    let exponent = (31 - magnitude.leading_zeros() as i32) - 7;
    let mantissa = (magnitude >> (exponent + 3)) & 0x0F;
    !(sign | ((exponent as u8) << 4) | mantissa as u8)
}

struct Pbx {
    server: E2eTestServer,
    /// Keeps the hold music file alive.
    _dir: tempfile::TempDir,
}

impl Pbx {
    async fn start(timeout_secs: u64) -> Result<Self> {
        let _ = tracing_subscriber::fmt::try_init();
        let dir = tempfile::tempdir()?;
        let music = dir.path().join("music.wav");
        let spec = WavSpec {
            channels: 1,
            sample_rate: 8000,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        };
        let mut wav = WavWriter::create(&music, spec)?;
        for sample in tone(MUSIC_HZ, 8000) {
            wav.write_sample(sample)?;
        }
        wav.finalize()?;

        let mut config = test_proxy_config(15064);
        config.media_proxy = MediaProxyMode::All;
        config.hold_music = Some(music.to_string_lossy().into_owned());
        config.call_park = Some(CallParkConfig {
            timeout_secs,
            ..Default::default()
        });
        let mut users = standard_test_users();
        for user in &mut users {
            user.is_support_webrtc = false;
        }
        // Application calls would bind the LAN address otherwise.
        let rtp_config = RtpConfig {
            external_ip: Some("127.0.0.1".to_string()),
            bind_ip: Some("127.0.0.1".to_string()),
            ..Default::default()
        };
        let inject = E2eTestServerInject {
            users,
            rtp_config: Some(rtp_config),
            ..Default::default()
        };
        Ok(Self {
            server: E2eTestServer::start_with_inject(config, inject).await?,
            _dir: dir,
        })
    }

    async fn phone(&self, name: &str) -> Result<Phone> {
        let media = RtpEndpoint::bind(0).await?;
        media.start_receiving();
        Ok(Phone {
            name: name.to_string(),
            ua: Arc::new(self.server.create_ua(name).await?),
            media: Arc::new(media),
            events: Arc::default(),
        })
    }

    /// `phone` transfers its call to the park code and, like desk phones do,
    /// hangs up once it is told that the transfer succeeded.
    async fn park(&self, phone: &Phone, dialog: &DialogId) -> Result<()> {
        let target = format!("sip:*2@{}", self.server.proxy_addr);
        assert_eq!(phone.ua.send_refer(dialog, &target).await?, 202);
        let result = phone
            .find("the result of the transfer", |event| match event {
                TestUaEvent::ReferNotify(id, body, state)
                    if id == dialog && state.starts_with("terminated") =>
                {
                    Some(body.clone())
                }
                _ => None,
            })
            .await;
        assert!(result.contains("SIP/2.0 200"), "{result}");
        phone.ua.hangup(dialog).await
    }

    async fn wait_no_calls(&self) {
        wait_until(Duration::from_secs(8), || async {
            self.server.get_active_calls().is_empty()
        })
        .await
        .expect("no call may be left over");
    }
}

#[derive(Clone)]
struct Phone {
    name: String,
    ua: Arc<TestUa>,
    media: Arc<RtpEndpoint>,
    /// Every event seen so far, so that waiting never loses one.
    events: Arc<Mutex<Vec<TestUaEvent>>>,
}

impl Phone {
    fn sdp(&self) -> String {
        make_sdp(self.media.local_port().unwrap())
    }

    async fn find<T>(&self, what: &str, select: impl Fn(&TestUaEvent) -> Option<T>) -> T {
        wait_for_value(Duration::from_secs(8), || async {
            let mut events = self.events.lock().await;
            events.extend(self.ua.process_dialog_events().await.unwrap());
            events.iter().find_map(&select)
        })
        .await
        .unwrap_or_else(|()| panic!("{}: timed out waiting for {what}", self.name))
    }

    /// The first call that is not one of `known` (compared by Call-ID: the
    /// test UA also reports its own outgoing call, still without a remote tag).
    async fn next_incoming(&self, known: &[&DialogId]) -> (DialogId, Option<String>) {
        self.find("an incoming call", |event| match event {
            TestUaEvent::IncomingCall(id, offer)
                if known.iter().all(|k| k.call_id != id.call_id) =>
            {
                Some((id.clone(), offer.clone()))
            }
            _ => None,
        })
        .await
    }

    async fn wait_released(&self, dialog: &DialogId) {
        self.find("its call to end", |event| {
            matches!(event, TestUaEvent::CallTerminated(id) if id == dialog).then_some(())
        })
        .await
    }

    async fn dial(&self, number: &str) -> Result<DialogId> {
        self.ua.make_call(number, Some(self.sdp())).await
    }

    /// Where the PBX expects the audio of this phone's outgoing call.
    async fn pbx_media(&self, dialog: &DialogId) -> SocketAddr {
        let sdp = self.ua.get_negotiated_answer_sdp(dialog).await.unwrap();
        extract_media_endpoint(&sdp).unwrap()
    }

    /// The tone this phone hears from now on.
    async fn wait_hears(&self, hz: f64) {
        wait_until(Duration::from_secs(8), || async {
            let start = self.media.captured_pcmu_payloads().len();
            // Judge 200 ms of audio received from here on.
            let fresh = wait_for_value(Duration::from_secs(2), || async {
                let payloads = self.media.captured_pcmu_payloads();
                (payloads.len() >= start + 10).then(|| payloads[start..].to_vec())
            })
            .await
            .unwrap_or_default();
            let heard: Vec<i16> = fresh
                .iter()
                .flat_map(|payload| mulaw_payload_to_samples(payload))
                .collect();
            let (found, power) = dominant_frequency(&heard, 8000, &[MUSIC_HZ, VOICE_HZ]);
            let other = MUSIC_HZ + VOICE_HZ - hz;
            let leaked = dominant_frequency(&heard, 8000, &[other]).1;
            rms(&heard) > 500.0 && found == hz && leaked < power / 20.0
        })
        .await
        .unwrap_or_else(|_| panic!("{} must hear {hz} Hz", self.name));
    }

    /// Talk (a tone) until the returned guard is dropped.
    fn talk(&self, to: SocketAddr) -> tokio_util::task::AbortOnDropHandle<()> {
        let media = self.media.clone();
        tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
            loop {
                media.send_pcmu_blocking(to, voice(), 20).await.unwrap();
            }
        }))
    }
}

/// `caller` calls `callee`, who answers. Returns both dialogs.
async fn connect(caller: &Phone, callee: &Phone) -> Result<(DialogId, DialogId)> {
    let call = tokio::spawn({
        let (caller, number) = (caller.clone(), callee.name.clone());
        async move { caller.dial(&number).await }
    });
    let (at_callee, _) = callee.next_incoming(&[]).await;
    callee
        .ua
        .answer_call(&at_callee, Some(callee.sdp()))
        .await?;
    Ok((call.await??, at_callee))
}

/// charlie takes the call back with `code`; the parked party hears charlie
/// instead of the music, and charlie hanging up releases it.
async fn assert_retrieved(
    pbx: &Pbx,
    parked: (&Phone, &DialogId),
    charlie: &Phone,
    code: &str,
) -> Result<()> {
    parked.0.wait_hears(MUSIC_HZ).await;
    let dialog = charlie.dial(code).await?;
    let talking = charlie.talk(charlie.pbx_media(&dialog).await);
    parked.0.wait_hears(VOICE_HZ).await;
    drop(talking);
    charlie.ua.hangup(&dialog).await?;
    parked.0.wait_released(parked.1).await;
    pbx.wait_no_calls().await;
    Ok(())
}

#[tokio::test]
async fn callee_parks_and_another_phone_retrieves() -> Result<()> {
    let pbx = Pbx::start(0).await?;
    let (alice, bob, charlie) = (
        pbx.phone("alice").await?,
        pbx.phone("bob").await?,
        pbx.phone("charlie").await?,
    );
    let (at_alice, at_bob) = connect(&alice, &bob).await?;
    pbx.park(&bob, &at_bob).await?;
    assert_retrieved(&pbx, (&alice, &at_alice), &charlie, "*1").await?;
    pbx.server.stop();
    Ok(())
}

/// The phone that placed the call parks it: the called party stays.
#[tokio::test]
async fn caller_parks_and_another_phone_retrieves() -> Result<()> {
    let pbx = Pbx::start(0).await?;
    let (alice, bob, charlie) = (
        pbx.phone("alice").await?,
        pbx.phone("bob").await?,
        pbx.phone("charlie").await?,
    );
    let (at_alice, at_bob) = connect(&alice, &bob).await?;
    pbx.park(&alice, &at_alice).await?;
    assert_retrieved(&pbx, (&bob, &at_bob), &charlie, "*1").await?;
    pbx.server.stop();
    Ok(())
}

/// Desk phones put the call on hold before they transfer it.
#[tokio::test]
async fn a_held_call_can_be_parked_and_retrieved_by_extension() -> Result<()> {
    let pbx = Pbx::start(0).await?;
    let (alice, bob, charlie) = (
        pbx.phone("alice").await?,
        pbx.phone("bob").await?,
        pbx.phone("charlie").await?,
    );
    let (at_alice, at_bob) = connect(&alice, &bob).await?;
    let hold = bob.sdp().replace("a=sendrecv", "a=sendonly");
    assert!(hold.contains("a=sendonly"));
    bob.ua.send_reinvite(&at_bob, Some(hold)).await?;
    pbx.park(&bob, &at_bob).await?;

    let error = charlie
        .dial("*1alice")
        .await
        .expect_err("alice parked none");
    assert!(error.to_string().contains("404"), "{error}");
    assert_retrieved(&pbx, (&alice, &at_alice), &charlie, "*1bob").await?;
    pbx.server.stop();
    Ok(())
}

#[tokio::test]
async fn parked_party_hanging_up_leaves_nothing_to_retrieve() -> Result<()> {
    let pbx = Pbx::start(0).await?;
    let (alice, bob) = (pbx.phone("alice").await?, pbx.phone("bob").await?);
    let (at_alice, at_bob) = connect(&alice, &bob).await?;
    pbx.park(&bob, &at_bob).await?;
    alice.wait_hears(MUSIC_HZ).await;
    alice.ua.hangup(&at_alice).await?;
    pbx.wait_no_calls().await;

    let error = bob.dial("*1").await.expect_err("nothing is parked");
    assert!(error.to_string().contains("404"), "{error}");
    let error = bob.dial("*2").await.expect_err("there is no call to park");
    assert!(error.to_string().contains("403"), "{error}");
    pbx.server.stop();
    Ok(())
}

#[tokio::test]
async fn parked_party_hanging_up_releases_the_retriever() -> Result<()> {
    let pbx = Pbx::start(0).await?;
    let (alice, bob) = (pbx.phone("alice").await?, pbx.phone("bob").await?);
    let (at_alice, at_bob) = connect(&alice, &bob).await?;
    pbx.park(&bob, &at_bob).await?;
    alice.wait_hears(MUSIC_HZ).await;
    let retrieved = bob.dial("*1").await?;
    alice.ua.hangup(&at_alice).await?;
    bob.wait_released(&retrieved).await;
    pbx.wait_no_calls().await;
    pbx.server.stop();
    Ok(())
}

/// Nobody retrieves the call: `parker` is rung, declines, and the call is
/// parked again. Rung once more, `parker` answers, the parties talk, and the
/// call can be parked and returned another time. After an answered return the
/// hangup ends the call instead of parking it again.
async fn assert_returned(
    pbx: &Pbx,
    parker: (&Phone, &DialogId),
    parked: (&Phone, &DialogId),
) -> Result<()> {
    pbx.park(parker.0, parker.1).await?;
    let (first, _) = parker.0.next_incoming(&[parker.1]).await;
    assert_eq!(
        parker.0.ua.incoming_from_user(&first).await.as_deref(),
        Some(parked.0.name.as_str()),
        "the returned call must show the parked party"
    );
    parker.0.ua.reject_call(&first).await?;
    parked.0.wait_hears(MUSIC_HZ).await;

    let (second, offer) = parker.0.next_incoming(&[parker.1, &first]).await;
    parker
        .0
        .ua
        .answer_call(&second, Some(parker.0.sdp()))
        .await?;
    let talking = parker
        .0
        .talk(extract_media_endpoint(&offer.unwrap()).unwrap());
    parked.0.wait_hears(VOICE_HZ).await;
    drop(talking);

    pbx.park(parker.0, &second).await?;
    let (third, offer) = parker.0.next_incoming(&[parker.1, &first, &second]).await;
    parker
        .0
        .ua
        .answer_call(&third, Some(parker.0.sdp()))
        .await?;
    let talking = parker
        .0
        .talk(extract_media_endpoint(&offer.unwrap()).unwrap());
    parked.0.wait_hears(VOICE_HZ).await;
    drop(talking);
    parker.0.ua.hangup(&third).await?;
    parked.0.wait_released(parked.1).await;
    pbx.wait_no_calls().await;
    Ok(())
}

#[tokio::test]
async fn unretrieved_call_returns_to_the_callee_that_parked_it() -> Result<()> {
    let pbx = Pbx::start(1).await?;
    let (alice, bob) = (pbx.phone("alice").await?, pbx.phone("bob").await?);
    let (at_alice, at_bob) = connect(&alice, &bob).await?;
    assert_returned(&pbx, (&bob, &at_bob), (&alice, &at_alice)).await?;
    pbx.server.stop();
    Ok(())
}

#[tokio::test]
async fn unretrieved_call_returns_to_the_caller_that_parked_it() -> Result<()> {
    let pbx = Pbx::start(1).await?;
    let (alice, bob) = (pbx.phone("alice").await?, pbx.phone("bob").await?);
    let (at_alice, at_bob) = connect(&alice, &bob).await?;
    assert_returned(&pbx, (&alice, &at_alice), (&bob, &at_bob)).await?;
    pbx.server.stop();
    Ok(())
}
