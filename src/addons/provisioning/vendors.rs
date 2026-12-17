//! Vendor file names and configuration formats.
//!
//! Yealink is tested against real devices (AX83H). Snom, Grandstream and
//! Fanvil follow the vendors' documentation and are marked untested; check
//! the keys against the admin guide of the model before relying on them.

use super::config::BlfTransfer;
pub use super::models::KeyKind;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Vendor {
    Yealink,
    Snom,
    Grandstream,
    Fanvil,
}

impl Vendor {
    pub const ALL: [Vendor; 4] = [Self::Yealink, Self::Snom, Self::Grandstream, Self::Fanvil];

    pub fn id(self) -> &'static str {
        match self {
            Self::Yealink => "yealink",
            Self::Snom => "snom",
            Self::Grandstream => "grandstream",
            Self::Fanvil => "fanvil",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|v| v.id() == id.to_ascii_lowercase())
    }

    /// SIP accounts the built-in template fills.
    pub fn max_lines(self) -> usize {
        match self {
            Self::Yealink => 16,
            Self::Snom => 12,
            Self::Grandstream => 2,
            Self::Fanvil => 1,
        }
    }

    /// Verified against a real device.
    pub fn tested(self) -> bool {
        matches!(self, Self::Yealink)
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Self::Snom | Self::Grandstream => "application/xml; charset=utf-8",
            Self::Yealink | Self::Fanvil => "text/plain; charset=utf-8",
        }
    }
}

/// What a fetched file name asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileRequest {
    /// The per-device file of this MAC.
    Device(String),
    /// A model-wide/common file; answered with an empty configuration.
    Common,
    /// Yealink `<mac>.boot`: lists the configuration files to load.
    Boot(String),
}

/// Normalize a MAC to 12 lowercase hex digits.
pub fn normalize_mac(raw: &str) -> Option<String> {
    let hex: String = raw
        .chars()
        .filter(|c| !matches!(c, ':' | '-' | '.'))
        .collect::<String>()
        .to_ascii_lowercase();
    (hex.len() == 12 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hex)
}

fn is_hex_mac(s: &str) -> Option<String> {
    (s.len() == 12).then(|| normalize_mac(s)).flatten()
}

/// Map a requested file name to a device or common file.
pub fn parse_file(vendor: Vendor, file: &str) -> Option<FileRequest> {
    let file = file.rsplit('/').next().unwrap_or(file);
    let lower = file.to_ascii_lowercase();
    match vendor {
        Vendor::Yealink | Vendor::Fanvil => {
            // Newer Yealink firmware (e.g. AX83H) asks for `<mac>.boot`
            // first; a missing common boot file makes it fall back to the
            // `.cfg` files.
            if vendor == Vendor::Yealink
                && let Some(stem) = lower.strip_suffix(".boot")
            {
                return is_hex_mac(stem).map(FileRequest::Boot);
            }
            let stem = lower.strip_suffix(".cfg")?;
            if let Some(mac) = is_hex_mac(stem) {
                return Some(FileRequest::Device(mac));
            }
            // Yealink y0000000000xx.cfg, Fanvil f0xxxxxx.cfg (model files).
            let common = (stem.starts_with('y') || stem.starts_with('f'))
                && stem.len() > 1
                && stem[1..].bytes().all(|b| b.is_ascii_alphanumeric());
            common.then_some(FileRequest::Common)
        }
        Vendor::Snom => {
            if let Some(stem) = lower.strip_suffix(".xml")
                && let Some(mac) = is_hex_mac(stem)
            {
                return Some(FileRequest::Device(mac));
            }
            let stem = lower.strip_suffix(".htm")?;
            if !stem.starts_with("snom") {
                return None;
            }
            match stem.rsplit_once('-') {
                Some((_, mac)) => is_hex_mac(mac).map(FileRequest::Device),
                None => Some(FileRequest::Common),
            }
        }
        Vendor::Grandstream => {
            let stem = lower.strip_suffix(".xml").unwrap_or(&lower);
            let rest = stem.strip_prefix("cfg")?;
            if rest.is_empty() {
                return Some(FileRequest::Common);
            }
            is_hex_mac(rest).map(FileRequest::Device)
        }
    }
}

/// One SIP account of a device.
#[derive(Debug, Clone, Serialize)]
pub struct LineData {
    pub index: usize,
    pub extension: String,
    pub display_name: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlfKey {
    pub number: String,
    pub label: String,
}

/// One programmable key, in key order (after the line keys on Yealink).
#[derive(Debug, Clone, Serialize)]
pub struct KeyData {
    pub kind: KeyKind,
    /// Extension (`blf`) or number (`speed_dial`); empty otherwise.
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PhonebookData {
    pub url: String,
    pub name: String,
    pub user: String,
    pub password: String,
}

/// Everything a template needs.
#[derive(Debug, Clone, Serialize)]
pub struct RenderData {
    pub vendor: Vendor,
    pub mac: String,
    pub lines: Vec<LineData>,
    pub sip_host: String,
    pub sip_port: u16,
    /// `udp`, `tcp` or `tls`.
    pub transport: String,
    /// Base URL for later fetches (ends with `/`).
    pub provisioning_url: String,
    /// Credentials for later fetches; only on the setup delivery.
    pub provisioning_user: Option<String>,
    pub provisioning_password: Option<String>,
    pub phonebook: Option<PhonebookData>,
    pub feature_key_sync: bool,
    /// Directed call pickup code for ringing BLF keys (e.g. `**`).
    pub pickup_code: Option<String>,
    pub blf_transfer: Option<BlfTransfer>,
    /// Minutes between re-fetches; `0` = power-on only.
    pub resync_interval_mins: u32,
    pub protect_local_settings: Option<bool>,
    /// The BLF keys among `keys`, for templates written before key layouts.
    pub blf: Vec<BlfKey>,
    /// Programmable keys: the device's own layout or the automatic BLF keys.
    pub keys: Vec<KeyData>,
    pub time_zone: Option<String>,
    pub time_zone_name: Option<String>,
    pub ntp_server: Option<String>,
    pub language: Option<String>,
}

/// Configuration values must not break out of their `key = value` line.
fn line_value(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

fn xml(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub fn render(data: &RenderData) -> String {
    match data.vendor {
        Vendor::Yealink => render_yealink(data),
        Vendor::Snom => render_snom(data),
        Vendor::Grandstream => render_grandstream(data),
        Vendor::Fanvil => render_fanvil(data),
    }
}

/// Yealink boot file pointing at the device's configuration. It holds no
/// secrets: the `.cfg` it includes is fetched (and authenticated) on its own.
pub fn render_yealink_boot(provisioning_url: &str, mac: &str) -> String {
    format!(
        "#!version:1.0.0.1\n## The header above must appear as-is in the first line\ninclude:config \"{}{}.cfg\"\n# Settings removed from the configuration return to factory defaults.\noverwrite_mode = 1\n",
        line_value(provisioning_url).replace('"', ""),
        mac
    )
}

/// An empty configuration for model/common files.
pub fn render_common(vendor: Vendor) -> String {
    match vendor {
        Vendor::Yealink => "#!version:1.0.0.1\n".to_string(),
        Vendor::Snom => {
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<settings>\n</settings>\n".to_string()
        }
        Vendor::Grandstream => "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<gs_provision version=\"1\">\n  <config version=\"1\">\n  </config>\n</gs_provision>\n".to_string(),
        Vendor::Fanvil => "<<VOIP CONFIG FILE>>Version:2.0000000000\n<<END OF FILE>>\n".to_string(),
    }
}

fn yealink_transport(transport: &str) -> u8 {
    match transport {
        "tcp" => 1,
        "tls" => 2,
        _ => 0,
    }
}

fn render_yealink(d: &RenderData) -> String {
    let mut out = String::from("#!version:1.0.0.1\n");
    let mut kv = |key: &str, value: &str| {
        out.push_str(key);
        out.push_str(" = ");
        out.push_str(&line_value(value));
        out.push('\n');
    };
    for line in &d.lines {
        let a = format!("account.{}", line.index);
        kv(&format!("{a}.enable"), "1");
        kv(&format!("{a}.label"), &line.display_name);
        kv(&format!("{a}.display_name"), &line.display_name);
        kv(&format!("{a}.auth_name"), &line.extension);
        kv(&format!("{a}.user_name"), &line.extension);
        kv(&format!("{a}.password"), &line.password);
        kv(&format!("{a}.sip_server.1.address"), &d.sip_host);
        kv(&format!("{a}.sip_server.1.port"), &d.sip_port.to_string());
        kv(
            &format!("{a}.sip_server.1.transport_type"),
            &yealink_transport(&d.transport).to_string(),
        );
        // Caller ID from P-Asserted-Identity, else From: the PBX names the
        // new party with an in-dialog PAI after a transfer, which the
        // default (From only) ignores on received calls.
        kv(&format!("{a}.cid_source"), "2");
    }
    let sync = if d.feature_key_sync { "1" } else { "0" };
    kv("features.feature_key_sync.enable", sync);
    kv("features.dnd.feature_key_sync.enable", sync);
    kv("features.forward.feature_key_sync.enable", sync);
    if let Some(pb) = &d.phonebook {
        kv("remote_phonebook.data.1.url", &pb.url);
        kv("remote_phonebook.data.1.name", &pb.name);
        kv("remote_phonebook.data.1.username", &pb.user);
        kv("remote_phonebook.data.1.password", &pb.password);
        kv("features.remote_phonebook.enable", "1");
    }
    if let Some(code) = &d.pickup_code {
        kv("features.pickup.direct_pickup_enable", "1");
        kv("features.pickup.direct_pickup_code", code);
    }
    if let Some(mode) = d.blf_transfer {
        let value = match mode {
            BlfTransfer::NewCall => "0",
            BlfTransfer::Attended => "1",
            BlfTransfer::Blind => "2",
        };
        kv("transfer.dsskey_deal_type", value);
    }
    for (i, key) in d.keys.iter().enumerate() {
        let k = format!("linekey.{}", i + 1 + d.lines.len());
        // Yealink DSS key types: 16 BLF, 13 speed dial, 5 DND, 0 unused.
        let kind = match key.kind {
            KeyKind::Blf => "16",
            KeyKind::SpeedDial => "13",
            KeyKind::Dnd => "5",
            KeyKind::None => "0",
        };
        kv(&format!("{k}.type"), kind);
        if key.kind == KeyKind::None {
            continue;
        }
        kv(&format!("{k}.value"), &key.value);
        kv(&format!("{k}.label"), &key.label);
        kv(&format!("{k}.line"), "1");
        // Pressed while the watched extension rings, the key dials this
        // code followed by the ringing extension it reads from the BLF
        // NOTIFY (`**` + `112`), so the field holds the code only.
        if key.kind == KeyKind::Blf
            && let Some(code) = &d.pickup_code
        {
            kv(&format!("{k}.extension"), code);
        }
    }
    if let Some(tz) = &d.time_zone {
        kv("local_time.time_zone", tz);
    }
    if let Some(name) = &d.time_zone_name {
        kv("local_time.time_zone_name", name);
    }
    if let Some(ntp) = &d.ntp_server {
        kv("local_time.ntp_server1", ntp);
    }
    if let Some(lang) = &d.language {
        kv("lang.gui", lang);
    }
    kv("static.auto_provision.power_on", "1");
    if d.resync_interval_mins > 0 {
        kv("static.auto_provision.repeat.enable", "1");
        kv(
            "static.auto_provision.repeat.minutes",
            &d.resync_interval_mins.to_string(),
        );
    } else {
        kv("static.auto_provision.repeat.enable", "0");
    }
    if let Some(protect) = d.protect_local_settings {
        kv(
            "static.auto_provision.custom.protect",
            if protect { "1" } else { "0" },
        );
    }
    kv("static.auto_provision.server.url", &d.provisioning_url);
    if let (Some(user), Some(pass)) = (&d.provisioning_user, &d.provisioning_password) {
        kv("static.auto_provision.server.username", user);
        kv("static.auto_provision.server.password", pass);
    }
    out
}

fn render_snom(d: &RenderData) -> String {
    let mut s =
        String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<settings>\n<phone-settings>\n");
    let host = format!("{}:{}", d.sip_host, d.sip_port);
    for line in &d.lines {
        let i = line.index;
        s.push_str(&format!(
            "  <user_active idx=\"{i}\" perm=\"\">on</user_active>\n"
        ));
        s.push_str(&format!(
            "  <user_realname idx=\"{i}\" perm=\"\">{}</user_realname>\n",
            xml(&line.display_name)
        ));
        s.push_str(&format!(
            "  <user_name idx=\"{i}\" perm=\"\">{}</user_name>\n",
            xml(&line.extension)
        ));
        s.push_str(&format!(
            "  <user_pname idx=\"{i}\" perm=\"\">{}</user_pname>\n",
            xml(&line.extension)
        ));
        s.push_str(&format!(
            "  <user_pass idx=\"{i}\" perm=\"\">{}</user_pass>\n",
            xml(&line.password)
        ));
        s.push_str(&format!(
            "  <user_host idx=\"{i}\" perm=\"\">{}</user_host>\n",
            xml(&host)
        ));
    }
    if let Some(pb) = &d.phonebook {
        s.push_str(&format!(
            "  <tbook_csv_url perm=\"\">{}</tbook_csv_url>\n",
            xml(&pb.url)
        ));
    }
    let server = match (&d.provisioning_user, &d.provisioning_password) {
        (Some(user), Some(pass)) => d.provisioning_url.replacen(
            "://",
            &format!("://{}:{}@", urlencoding(user), urlencoding(pass)),
            1,
        ),
        _ => d.provisioning_url.clone(),
    };
    s.push_str(&format!(
        "  <setting_server perm=\"\">{}{{mac}}.xml</setting_server>\n",
        xml(&server)
    ));
    s.push_str("</phone-settings>\n<functionKeys>\n");
    for (i, key) in d.keys.iter().enumerate() {
        let function = match key.kind {
            KeyKind::Blf => format!("blf &lt;sip:{}@{}&gt;", xml(&key.value), xml(&d.sip_host)),
            KeyKind::SpeedDial => format!("speed {}", xml(&key.value)),
            KeyKind::Dnd => "dnd".to_string(),
            KeyKind::None => "none".to_string(),
        };
        s.push_str(&format!(
            "  <fkey idx=\"{i}\" context=\"active\" label=\"{}\" perm=\"\">{function}</fkey>\n",
            xml(&key.label),
        ));
    }
    s.push_str("</functionKeys>\n</settings>\n");
    s
}

fn urlencoding(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// Grandstream P-values of account 1 and 2.
const GS_ACCOUNTS: [[u16; 6]; 2] = [
    // active, name, server, user id, auth id, password ; display name below
    [271, 270, 47, 35, 36, 34],
    [401, 417, 402, 404, 405, 406],
];
const GS_DISPLAY: [u16; 2] = [3, 407];

fn render_grandstream(d: &RenderData) -> String {
    let mut s = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<gs_provision version=\"1\">\n  <mac>{}</mac>\n  <config version=\"1\">\n",
        d.mac
    );
    let mut p = |n: u16, v: &str| s.push_str(&format!("    <P{n}>{}</P{n}>\n", xml(v)));
    let server = format!("{}:{}", d.sip_host, d.sip_port);
    for line in d.lines.iter().take(2) {
        let idx = line.index - 1;
        let [active, name, srv, user, auth, pass] = GS_ACCOUNTS[idx];
        p(active, "1");
        p(name, &line.display_name);
        p(srv, &server);
        p(user, &line.extension);
        p(auth, &line.extension);
        p(pass, &line.password);
        p(GS_DISPLAY[idx], &line.display_name);
    }
    if let Some(pb) = &d.phonebook {
        p(330, "1");
        p(331, &pb.url);
    }
    p(
        212,
        if d.provisioning_url.starts_with("https") {
            "2"
        } else {
            "1"
        },
    );
    p(
        237,
        d.provisioning_url
            .split("://")
            .nth(1)
            .unwrap_or(&d.provisioning_url),
    );
    if let (Some(user), Some(pass)) = (&d.provisioning_user, &d.provisioning_password) {
        p(1360, user);
        p(1361, pass);
    }
    s.push_str("  </config>\n</gs_provision>\n");
    s
}

fn render_fanvil(d: &RenderData) -> String {
    let mut s = String::from(
        "<<VOIP CONFIG FILE>>Version:2.0000000000\n\n<SIP CONFIG MODULE>\n--SIP Line List--  :\n",
    );
    if let Some(line) = d.lines.first() {
        for (key, value) in [
            ("Phone Number", line.extension.as_str()),
            ("Display Name", line.display_name.as_str()),
            ("Register Addr", d.sip_host.as_str()),
            ("Register Port", &d.sip_port.to_string()),
            ("Register User", line.extension.as_str()),
            ("Register Pswd", line.password.as_str()),
            ("Enable Reg", "1"),
        ] {
            s.push_str(&format!("SIP1 {key:<19}:{}\n", line_value(value)));
        }
    }
    s.push_str("\n<AUTOUPDATE CONFIG MODULE>\n");
    s.push_str(&format!(
        "Download Server IP  :{}\n",
        line_value(&d.provisioning_url)
    ));
    if let (Some(user), Some(pass)) = (&d.provisioning_user, &d.provisioning_password) {
        s.push_str(&format!("Download Username   :{}\n", line_value(user)));
        s.push_str(&format!("Download password   :{}\n", line_value(pass)));
    }
    s.push_str("<<END OF FILE>>\n");
    s
}

// ── Custom settings ──────────────────────────────────────────────────────

/// Compile a custom-settings template without rendering it, so the console
/// can refuse a syntax error before it is stored.
pub fn check_custom(template: &str) -> Result<(), String> {
    let env = minijinja::Environment::new();
    env.template_from_str(template)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Render a custom-settings template with the device's data. Every printed
/// value is escaped for the vendor's format (no line breaks in key-value
/// files, XML escaping in XML files), so a name cannot add settings.
pub fn render_custom(vendor: Vendor, template: &str, data: &RenderData) -> Result<String, String> {
    let mut env = minijinja::Environment::new();
    env.set_formatter(move |out, _state, value| {
        if value.is_undefined() || value.is_none() {
            return Ok(());
        }
        let text = value.to_string();
        let escaped = match vendor {
            Vendor::Snom | Vendor::Grandstream => xml(&text),
            Vendor::Yealink | Vendor::Fanvil => line_value(&text),
        };
        out.write_str(&escaped)
            .map_err(|_| minijinja::Error::new(minijinja::ErrorKind::WriteFailure, "write failed"))
    });
    env.render_str(template, data).map_err(|e| e.to_string())
}

/// Add rendered custom settings to a generated configuration.
///
/// * Yealink: a `key = value` line replaces the generated line of the same
///   key, so custom settings override built-in ones.
/// * Snom: inserted before `</settings>`; wrap settings in
///   `<phone-settings>` or `<functionKeys>`.
/// * Grandstream: P-values inserted before `</config>`.
/// * Fanvil: inserted before `<<END OF FILE>>`.
///
/// For the XML and Fanvil formats a repeated setting is up to the phone.
pub fn apply_custom(vendor: Vendor, base: String, custom: &str) -> String {
    let custom = custom.trim();
    if custom.is_empty() {
        return base;
    }
    match vendor {
        Vendor::Yealink => {
            let key_of = |line: &str| -> Option<String> {
                let line = line.trim();
                if line.starts_with('#') {
                    return None;
                }
                line.split_once('=')
                    .map(|(key, _)| key.trim().to_string())
                    .filter(|key| !key.is_empty())
            };
            let overridden: std::collections::HashSet<String> =
                custom.lines().filter_map(key_of).collect();
            let mut out: String = base
                .lines()
                .filter(|line| key_of(line).is_none_or(|key| !overridden.contains(&key)))
                .map(|line| format!("{line}\n"))
                .collect();
            out.push_str("# Custom settings\n");
            for line in custom.lines() {
                // The version header belongs to the first line only.
                if line.trim_start().starts_with("#!version") {
                    continue;
                }
                out.push_str(line);
                out.push('\n');
            }
            out
        }
        Vendor::Snom => insert_before(base, "</settings>", custom),
        Vendor::Grandstream => insert_before(base, "  </config>", custom),
        Vendor::Fanvil => insert_before(base, "<<END OF FILE>>", custom),
    }
}

fn insert_before(base: String, marker: &str, custom: &str) -> String {
    match base.rfind(marker) {
        Some(at) => format!("{}{custom}\n{}", &base[..at], &base[at..]),
        None => format!("{base}{custom}\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(vendor: Vendor) -> RenderData {
        RenderData {
            vendor,
            mac: "805ec0123456".into(),
            lines: vec![LineData {
                index: 1,
                extension: "1001".into(),
                display_name: "Max\nevil = 1".into(),
                password: "s3cret&<".into(),
            }],
            sip_host: "pbx.lan".into(),
            sip_port: 5060,
            transport: "udp".into(),
            provisioning_url: "http://pbx.lan:8080/provision/yealink/".into(),
            provisioning_user: Some("805ec0123456".into()),
            provisioning_password: Some("devpass".into()),
            phonebook: Some(PhonebookData {
                url: "http://pbx.lan:8080/phonebook/yealink.xml".into(),
                name: "Firma".into(),
                user: "1001".into(),
                password: "s3cret&<".into(),
            }),
            feature_key_sync: true,
            pickup_code: Some("**".into()),
            blf_transfer: Some(BlfTransfer::Blind),
            resync_interval_mins: 1440,
            protect_local_settings: Some(false),
            blf: vec![BlfKey {
                number: "1002".into(),
                label: "Erika".into(),
            }],
            keys: vec![KeyData {
                kind: KeyKind::Blf,
                value: "1002".into(),
                label: "Erika".into(),
            }],
            time_zone: Some("+1".into()),
            time_zone_name: Some("Germany(Berlin)".into()),
            ntp_server: None,
            language: Some("German".into()),
        }
    }

    #[test]
    fn normalizes_macs() {
        assert_eq!(
            normalize_mac("80:5E:C0:12:34:56").as_deref(),
            Some("805ec0123456")
        );
        assert_eq!(
            normalize_mac("805e-c012-3456").as_deref(),
            Some("805ec0123456")
        );
        assert_eq!(normalize_mac("805ec012345"), None);
        assert_eq!(normalize_mac("zz5ec0123456"), None);
    }

    #[test]
    fn parses_vendor_file_names() {
        assert_eq!(
            parse_file(Vendor::Yealink, "805EC0123456.cfg"),
            Some(FileRequest::Device("805ec0123456".into()))
        );
        assert_eq!(
            parse_file(Vendor::Yealink, "y000000000000.cfg"),
            Some(FileRequest::Common)
        );
        assert_eq!(parse_file(Vendor::Yealink, "../../etc/passwd"), None);
        assert_eq!(parse_file(Vendor::Yealink, "805ec0123456-local.cfg"), None);
        assert_eq!(
            parse_file(Vendor::Snom, "snomD785-000413123456.htm"),
            Some(FileRequest::Device("000413123456".into()))
        );
        assert_eq!(
            parse_file(Vendor::Snom, "snomD785.htm"),
            Some(FileRequest::Common)
        );
        assert_eq!(
            parse_file(Vendor::Grandstream, "cfg000b82123456.xml"),
            Some(FileRequest::Device("000b82123456".into()))
        );
        assert_eq!(
            parse_file(Vendor::Grandstream, "cfg.xml"),
            Some(FileRequest::Common)
        );
    }

    #[test]
    fn yealink_config_has_account_phonebook_blf_and_credentials() {
        let cfg = render(&data(Vendor::Yealink));
        assert!(cfg.starts_with("#!version:1.0.0.1\n"));
        assert!(cfg.contains("account.1.user_name = 1001\n"));
        assert!(cfg.contains("account.1.password = s3cret&<\n"));
        assert!(cfg.contains("account.1.sip_server.1.address = pbx.lan\n"));
        assert!(cfg.contains("account.1.cid_source = 2\n"));
        assert!(
            cfg.contains(
                "remote_phonebook.data.1.url = http://pbx.lan:8080/phonebook/yealink.xml\n"
            )
        );
        assert!(cfg.contains("features.feature_key_sync.enable = 1\n"));
        assert!(cfg.contains("features.dnd.feature_key_sync.enable = 1\n"));
        assert!(cfg.contains("features.forward.feature_key_sync.enable = 1\n"));
        assert!(cfg.contains("static.auto_provision.repeat.enable = 1\n"));
        assert!(cfg.contains("static.auto_provision.repeat.minutes = 1440\n"));
        assert!(cfg.contains("static.auto_provision.custom.protect = 0\n"));
        assert!(cfg.contains("linekey.2.type = 16\n"));
        assert!(cfg.contains("linekey.2.value = 1002\n"));
        assert!(cfg.contains("linekey.2.extension = **\n"));
        assert!(cfg.contains("features.pickup.direct_pickup_code = **\n"));
        assert!(cfg.contains("transfer.dsskey_deal_type = 2\n"));
        assert!(cfg.contains("static.auto_provision.server.password = devpass\n"));
        // A newline in a display name cannot inject another key.
        assert!(cfg.contains("account.1.display_name = Maxevil = 1\n"));
        assert!(!cfg.contains("\nevil = 1"));
    }

    #[test]
    fn blf_transfer_mode_is_left_to_the_phone_unless_set() {
        let mut d = data(Vendor::Yealink);
        d.blf_transfer = None;
        assert!(!render(&d).contains("transfer.dsskey_deal_type"));
        for (mode, value) in [("new_call", "0"), ("attended", "1"), ("blind", "2")] {
            let cfg: super::super::config::ProvisioningConfig =
                toml::from_str(&format!("blf_transfer = \"{mode}\"")).unwrap();
            d.blf_transfer = cfg.blf_transfer;
            assert!(
                render(&d).contains(&format!("transfer.dsskey_deal_type = {value}\n")),
                "{mode}"
            );
        }
    }

    #[test]
    fn credentials_are_left_out_after_setup() {
        let mut d = data(Vendor::Yealink);
        d.provisioning_user = None;
        d.provisioning_password = None;
        let cfg = render(&d);
        assert!(cfg.contains("static.auto_provision.server.url"));
        assert!(!cfg.contains("static.auto_provision.server.password"));
    }

    #[test]
    fn xml_vendors_escape_values() {
        for vendor in [Vendor::Snom, Vendor::Grandstream] {
            let cfg = render(&data(vendor));
            assert!(cfg.contains("s3cret&amp;&lt;"), "{vendor:?}: {cfg}");
            assert!(!cfg.contains("s3cret&<"), "{vendor:?}");
        }
        let fanvil = render(&data(Vendor::Fanvil));
        assert!(fanvil.contains("SIP1 Register User      :1001\n"));
    }

    fn key(kind: KeyKind, value: &str, label: &str) -> KeyData {
        KeyData {
            kind,
            value: value.into(),
            label: label.into(),
        }
    }

    #[test]
    fn yealink_key_layout_sets_each_key_type() {
        let mut d = data(Vendor::Yealink);
        d.keys = vec![
            key(KeyKind::Blf, "1002", "Erika"),
            key(KeyKind::SpeedDial, "7000", "Lager"),
            key(KeyKind::Dnd, "", "DND"),
            key(KeyKind::None, "", ""),
        ];
        let cfg = render(&d);
        // Line 1 is linekey 1; the layout starts at linekey 2.
        for (k, kind) in [(2, "16"), (3, "13"), (4, "5"), (5, "0")] {
            assert!(
                cfg.contains(&format!("linekey.{k}.type = {kind}\n")),
                "linekey {k}: {cfg}"
            );
        }
        assert!(cfg.contains("linekey.3.value = 7000\n"));
        assert!(cfg.contains("linekey.3.label = Lager\n"));
        assert!(cfg.contains("linekey.2.extension = **\n"));
        assert!(
            !cfg.contains("linekey.3.extension"),
            "only BLF keys carry the pickup code"
        );
        assert!(
            !cfg.contains("linekey.5.value"),
            "an unused key stays empty"
        );
    }

    #[test]
    fn snom_key_layout_maps_to_function_keys() {
        let mut d = data(Vendor::Snom);
        d.keys = vec![
            key(KeyKind::SpeedDial, "7000", "Lager"),
            key(KeyKind::Dnd, "", "DND"),
        ];
        let cfg = render(&d);
        assert!(cfg.contains(">speed 7000</fkey>"), "{cfg}");
        assert!(cfg.contains("label=\"DND\" perm=\"\">dnd</fkey>"), "{cfg}");
    }

    #[test]
    fn yealink_custom_settings_override_generated_lines() {
        let d = data(Vendor::Yealink);
        let custom = render_custom(
            Vendor::Yealink,
            "#!version:1.0.0.1\nlang.gui = English\nstatic.security.user_password = user:{{ mac }}\n",
            &d,
        )
        .unwrap();
        let cfg = apply_custom(Vendor::Yealink, render(&d), &custom);
        assert!(!cfg.contains("lang.gui = German"), "{cfg}");
        assert_eq!(cfg.matches("lang.gui = English\n").count(), 1);
        assert!(cfg.contains("static.security.user_password = user:805ec0123456\n"));
        assert_eq!(
            cfg.matches("#!version").count(),
            1,
            "only the generated header"
        );
        assert!(cfg.starts_with("#!version:1.0.0.1\n"));
    }

    #[test]
    fn custom_values_cannot_add_settings() {
        let d = data(Vendor::Yealink);
        let custom = render_custom(
            Vendor::Yealink,
            "custom.label = {{ lines[0].display_name }}",
            &d,
        )
        .unwrap();
        assert_eq!(custom, "custom.label = Maxevil = 1");
        let xml_custom = render_custom(
            Vendor::Snom,
            "<user_pass idx=\"1\">{{ lines[0].password }}</user_pass>",
            &data(Vendor::Snom),
        )
        .unwrap();
        assert_eq!(
            xml_custom,
            "<user_pass idx=\"1\">s3cret&amp;&lt;</user_pass>"
        );
    }

    #[test]
    fn custom_settings_go_inside_the_xml_and_fanvil_files() {
        for (vendor, closing) in [
            (Vendor::Snom, "</settings>"),
            (Vendor::Grandstream, "  </config>"),
            (Vendor::Fanvil, "<<END OF FILE>>"),
        ] {
            let cfg = apply_custom(vendor, render(&data(vendor)), "CUSTOM-LINE");
            let custom_at = cfg.find("CUSTOM-LINE").expect("inserted");
            assert!(custom_at < cfg.rfind(closing).unwrap(), "{vendor:?}: {cfg}");
        }
        let untouched = render(&data(Vendor::Snom));
        assert_eq!(
            apply_custom(Vendor::Snom, untouched.clone(), "  \n"),
            untouched
        );
    }

    #[test]
    fn custom_syntax_errors_are_found_before_rendering() {
        assert!(check_custom("lang.gui = {{ language }}").is_ok());
        assert!(check_custom("lang.gui = {{ language").is_err());
        assert!(check_custom("{% if %}").is_err());
    }
}
