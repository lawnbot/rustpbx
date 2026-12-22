//! `[addons.provisioning]` settings.

use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use std::net::IpAddr;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct ProvisioningConfig {
    /// Base path phones fetch from (`<path>/<vendor>/<file>`).
    pub path: String,
    /// Client networks allowed to fetch configurations. Required: with an
    /// empty list every request is refused (provisioning is LAN only).
    pub allowed_ips: Vec<String>,
    /// Refuse plain HTTP.
    pub require_tls: bool,
    /// Minutes a device may fetch its first configuration without the
    /// per-device password after "allow setup" in the console.
    pub setup_window_mins: u32,
    /// SIP server the phones register to. Default: the host the phone used
    /// to reach the provisioning URL.
    pub sip_server: Option<String>,
    /// SIP port. Default: `[proxy] udp_port`, else 5060.
    pub sip_port: Option<u16>,
    /// `udp`, `tcp` or `tls`.
    pub transport: String,
    /// Base URL phones use for later fetches. Default: derived from the
    /// request (`http(s)://<host><path>/<vendor>/`).
    pub provisioning_url: Option<String>,
    /// Remote phonebook URL per vendor, e.g.
    /// `http://pbx:8080/phonebook/{vendor}.xml` (`{vendor}` is replaced).
    /// The phone authenticates with the SIP credentials of its first line.
    pub phonebook_url: Option<String>,
    pub phonebook_name: String,
    /// Feature-key synchronization of the phones' DND / forwarding keys.
    /// Default: on when the PBX accepts it (`[proxy.feature_codes]
    /// key_sync = true`); `false` keeps the keys local to the phone.
    pub feature_key_sync: Option<bool>,
    /// Directed call pickup code (Yealink): a ringing BLF key dials it
    /// followed by the watched extension. Default: `[proxy] pickup_prefix`; an empty
    /// string turns BLF pickup off.
    pub pickup_code: Option<String>,
    /// What a BLF key does when pressed during a call (Yealink
    /// `transfer.dsskey_deal_type`). Unset: the phone's default.
    pub blf_transfer: Option<BlfTransfer>,
    /// Yealink `local_time.time_zone`, e.g. `+1`.
    pub time_zone: Option<String>,
    /// Yealink `local_time.time_zone_name`, e.g. `Germany(Berlin)`.
    pub time_zone_name: Option<String>,
    pub ntp_server: Option<String>,
    /// Phone UI language, e.g. `German`.
    pub language: Option<String>,
    /// Without per-device BLF keys: colleagues of the same department.
    pub blf_auto_department: bool,
    pub blf_max: usize,
    /// Directory with template overrides (`<vendor>.j2`).
    pub template_dir: String,
    /// Minutes between the phone's own re-fetches, so console changes reach
    /// it without a reboot (Yealink `static.auto_provision.repeat.*`; the
    /// phone skips unchanged files by MD5). `0` = only at power-on.
    pub resync_interval_mins: u32,
    /// Yealink `static.auto_provision.custom.protect`: `true` keeps settings
    /// changed on the phone over provisioned ones, `false` lets the PBX win.
    /// Unset: the phone's default.
    pub protect_local_settings: Option<bool>,
}

/// Action of a BLF key pressed during a call.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BlfTransfer {
    /// Put the call on hold and dial the extension.
    NewCall,
    /// Consult the extension; the transfer completes on the transfer key.
    Attended,
    /// Transfer the call to the extension at once.
    Blind,
}

impl Default for ProvisioningConfig {
    fn default() -> Self {
        Self {
            path: "/provision".to_string(),
            allowed_ips: Vec::new(),
            require_tls: false,
            setup_window_mins: 30,
            sip_server: None,
            sip_port: None,
            transport: "udp".to_string(),
            provisioning_url: None,
            phonebook_url: None,
            phonebook_name: "Phonebook".to_string(),
            feature_key_sync: None,
            pickup_code: None,
            blf_transfer: None,
            time_zone: None,
            time_zone_name: None,
            ntp_server: None,
            language: None,
            blf_auto_department: true,
            blf_max: 10,
            template_dir: "config/provisioning".to_string(),
            resync_interval_mins: 1440,
            protect_local_settings: None,
        }
    }
}

impl ProvisioningConfig {
    pub fn from_toml(value: Option<&toml::Value>) -> anyhow::Result<Self> {
        match value {
            Some(v) => Ok(v.clone().try_into()?),
            None => Ok(Self::default()),
        }
    }

    pub fn base_path(&self) -> String {
        let trimmed = self.path.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            "/provision".to_string()
        } else if trimmed.starts_with('/') {
            trimmed.to_string()
        } else {
            format!("/{trimmed}")
        }
    }

    /// Parsed `allowed_ips`; invalid entries are returned separately.
    pub fn networks(&self) -> (Vec<IpNet>, Vec<String>) {
        let mut nets = Vec::new();
        let mut invalid = Vec::new();
        for raw in &self.allowed_ips {
            let raw = raw.trim();
            if let Ok(net) = raw.parse::<IpNet>() {
                nets.push(net);
            } else if let Ok(ip) = raw.parse::<IpAddr>() {
                nets.push(IpNet::from(ip));
            } else {
                invalid.push(raw.to_string());
            }
        }
        (nets, invalid)
    }

    pub fn setup_window(&self) -> chrono::Duration {
        chrono::Duration::minutes(i64::from(self.setup_window_mins.clamp(1, 24 * 60)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_refuse_everyone() {
        let cfg = ProvisioningConfig::from_toml(None).unwrap();
        assert!(cfg.networks().0.is_empty());
        assert_eq!(cfg.base_path(), "/provision");
        assert_eq!(cfg.setup_window(), chrono::Duration::minutes(30));
    }

    #[test]
    fn parses_networks_and_window() {
        let value: toml::Value = toml::from_str(
            r#"
            allowed_ips = ["192.168.10.0/24", "10.1.1.1", "wlan"]
            setup_window_mins = 0
            "#,
        )
        .unwrap();
        let cfg = ProvisioningConfig::from_toml(Some(&value)).unwrap();
        let (nets, invalid) = cfg.networks();
        assert_eq!(nets.len(), 2);
        assert_eq!(invalid, vec!["wlan".to_string()]);
        assert_eq!(cfg.setup_window(), chrono::Duration::minutes(1));
    }
}
