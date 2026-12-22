//! Provisioning: "reload" and "restart" from the console reach a registered
//! phone as an out-of-dialog `NOTIFY` with `Event: check-sync`.

use anyhow::Result;
use rustpbx::addons::provisioning::vendors::Vendor;
use rustpbx::addons::provisioning::{NotifyOutcome, PhoneAction, notify_phone, registered_ip};
use std::time::Duration;
use tokio::net::UdpSocket;

use crate::common::e2e_test_server::E2eTestServer;

const WAIT: Duration = Duration::from_secs(5);

/// A desk phone as plain SIP over UDP.
struct Phone {
    socket: UdpSocket,
    server: std::net::SocketAddr,
}

impl Phone {
    async fn register(server: std::net::SocketAddr, user: &str, password: &str) -> Result<Self> {
        use rsipstack::sip::{Method, Uri, headers::auth::Algorithm, services::DigestGenerator};
        let socket = UdpSocket::bind("127.0.0.1:0").await?;
        let local = socket.local_addr()?;
        let realm = server.ip().to_string();
        let uri = format!("sip:{realm}");
        let response = DigestGenerator {
            username: user,
            password,
            algorithm: Algorithm::Md5,
            nonce: "n",
            method: &Method::Register,
            uri: &Uri::try_from(uri.as_str())?,
            realm: &realm,
            qop: None,
        }
        .compute();
        let message = format!(
            "REGISTER {uri} SIP/2.0\r\n\
             Via: SIP/2.0/UDP {local};rport;branch=z9hG4bK{branch}\r\n\
             Max-Forwards: 70\r\n\
             From: <sip:{user}@{realm}>;tag=phone\r\n\
             To: <sip:{user}@{realm}>\r\n\
             Call-ID: {call_id}\r\n\
             CSeq: 1 REGISTER\r\n\
             Contact: <sip:{user}@{local}>\r\n\
             Expires: 300\r\n\
             User-Agent: Yealink SIP-T73U 1.2.3.4\r\n\
             Authorization: Digest username=\"{user}\", realm=\"{realm}\", nonce=\"n\", \
             uri=\"{uri}\", response=\"{response}\", algorithm=MD5\r\n\
             Content-Length: 0\r\n\r\n",
            branch = uuid::Uuid::new_v4().simple(),
            call_id = uuid::Uuid::new_v4().simple(),
        );
        socket.send_to(message.as_bytes(), server).await?;
        let phone = Self { socket, server };
        loop {
            let text = phone.receive().await?;
            if text.starts_with("SIP/2.0 200") {
                return Ok(phone);
            }
            anyhow::ensure!(
                !text.starts_with("SIP/2.0 4"),
                "registration refused: {}",
                text.lines().next().unwrap_or_default()
            );
        }
    }

    async fn receive(&self) -> Result<String> {
        let mut buf = vec![0u8; 65535];
        let (n, _) = tokio::time::timeout(WAIT, self.socket.recv_from(&mut buf)).await??;
        Ok(String::from_utf8_lossy(&buf[..n]).into_owned())
    }

    /// The next NOTIFY, answered with `status`.
    async fn answer_notify(&self, status: &str) -> Result<String> {
        loop {
            let text = self.receive().await?;
            if !text.starts_with("NOTIFY") {
                continue;
            }
            let mut reply = format!("SIP/2.0 {status}\r\n");
            for line in text.lines().take_while(|l| !l.is_empty()) {
                let name = line
                    .split(':')
                    .next()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if ["via", "from", "to", "call-id", "cseq"].contains(&name.as_str()) {
                    reply.push_str(line);
                    reply.push_str("\r\n");
                }
            }
            reply.push_str("Content-Length: 0\r\n\r\n");
            self.socket.send_to(reply.as_bytes(), self.server).await?;
            return Ok(text);
        }
    }
}

fn header<'a>(message: &'a str, name: &str) -> Option<&'a str> {
    message.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

#[tokio::test]
async fn reboot_reaches_the_registered_phone_as_check_sync() -> Result<()> {
    let _ = tracing_subscriber::fmt::try_init();
    let server = E2eTestServer::start().await?;
    let phone = Phone::register(server.proxy_addr, "alice", "password123").await?;

    let sip = server.server_ref.clone();
    let sent = tokio::spawn(async move { notify_phone(&sip, "alice", PhoneAction::Reboot).await });
    let notify = phone.answer_notify("200 OK").await?;
    assert_eq!(header(&notify, "Event"), Some("check-sync;reboot=true"));
    assert!(
        notify.starts_with("NOTIFY sip:alice@127.0.0.1:"),
        "addressed to the registered contact: {notify}"
    );
    assert_eq!(sent.await??, NotifyOutcome::Accepted);
    server.stop();
    Ok(())
}

#[tokio::test]
async fn resync_refused_by_the_phone_is_reported() -> Result<()> {
    let _ = tracing_subscriber::fmt::try_init();
    let server = E2eTestServer::start().await?;
    let phone = Phone::register(server.proxy_addr, "alice", "password123").await?;

    let sip = server.server_ref.clone();
    let sent = tokio::spawn(async move { notify_phone(&sip, "alice", PhoneAction::Resync).await });
    let notify = phone.answer_notify("489 Bad Event").await?;
    assert_eq!(header(&notify, "Event"), Some("check-sync;reboot=false"));
    assert_eq!(sent.await??, NotifyOutcome::Refused(489));
    server.stop();
    Ok(())
}

#[tokio::test]
async fn unregistered_phone_is_reported() -> Result<()> {
    let _ = tracing_subscriber::fmt::try_init();
    let server = E2eTestServer::start().await?;
    assert_eq!(
        notify_phone(&server.server_ref, "bob", PhoneAction::Reboot).await?,
        NotifyOutcome::NotRegistered
    );
    server.stop();
    Ok(())
}

#[tokio::test]
async fn registered_ip_comes_from_the_registration() -> Result<()> {
    let _ = tracing_subscriber::fmt::try_init();
    let server = E2eTestServer::start().await?;
    let _phone = Phone::register(server.proxy_addr, "alice", "password123").await?;
    let sip = &server.server_ref;
    assert_eq!(
        registered_ip(sip, "alice", Vendor::Yealink, None).await,
        Some("127.0.0.1".to_string())
    );
    assert_eq!(registered_ip(sip, "alice", Vendor::Snom, None).await, None);
    assert_eq!(registered_ip(sip, "bob", Vendor::Yealink, None).await, None);
    server.stop();
    Ok(())
}
