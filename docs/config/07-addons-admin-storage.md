# Addons, Console & Admin

## Admin Console
Built-in web management interface. 

The console allows administrators to monitor system health and manage core platform settings without editing TOML files manually. Key management features include:
- **Platform**: Logging, External IP, and RTP port ranges.
- **Proxy Settings**: Realms, User Authentication Backends, Locator Webhooks, and HTTP Routers with built-in testing tools.
- **Storage**: Media recording paths and S3 bucket integrations.
- **Security**: ACL rule management.

```toml
[console]
base_path = "/console"
# API prefix for REST endpoints (default: "/api")
api_prefix = "/api"
# Static files HTTP path prefix (default: "/static")
static_path = "/static"
session_secret = "change-me-random-string-must-be-long"

# Allow first user to create account?
allow_registration = false

# Cookie security
secure_cookie = false # Set true behind HTTPS proxy

# Default locale and available locales (i18n)
# locale_default = "en"
# [console.locales]
# en = { name = "English", native_name = "English" }
# zh = { name = "Chinese", native_name = "中文" }

# API tokens for programmatic access to console REST APIs
# [[console.api_tokens]]
# token = "api-token-here"
# scopes = ["read", "write"]
# description = "Monitoring script token"

# Optional: override CDN URLs for frontend JS libraries.
# Configuring these to local paths or a nearby CDN mirror can significantly
# speed up page load / first-render time in restricted-network environments.
#
# Default values (loaded from public CDNs when not set):
#   alpine_js   = "https://cdnjs.cloudflare.com/ajax/libs/alpinejs/3.15.0/cdn.min.js"
#   tailwind_js = "https://cdnjs.cloudflare.com/ajax/libs/tailwindcss-browser/4.1.13/index.global.min.js"
#   chart_js    = "https://cdnjs.cloudflare.com/ajax/libs/Chart.js/4.5.0/chart.umd.min.js"
#   jssip_js    = "//jssip.net/download/releases/jssip-3.10.0.js"
#
# alpine_js   = "/static/js/alpine.min.js"
# tailwind_js = "/static/js/tailwind.min.js"
# chart_js    = "/static/js/chart.umd.min.js"
# jssip_js    = "/static/js/jssip.min.js"
```

## AMI (Asterisk Manager Interface)
TCP event stream for legacy integrations.

```toml
[ami]
# IP whitelist
allows = ["127.0.0.1", "10.0.1.10"]
```

## Generic Storage (`[storage]`)
Used by various addons (transcripts, wholesale exports, etc) to store blobs. Distinguishable from Call Recording storage.

```toml
# Local Storage
[storage]
type = "local"
path = "storage/blobs"

# S3 Storage
# [storage]
# type = "s3"
# vendor = "aws"
# bucket = "app-assets"
# region = "us-west-2"
# access_key = "..."
# secret_key = "..."
```

## Archive Addon
Auto-archives old data.

```toml
[archive]
enabled = true
archive_time = "03:00" # HH:MM
retention_days = 90
```

## Phonebook Addon
Serves the extension directory to desk phones as a remote phonebook, so users
can search colleagues by name on the phone and see names for internal calls.
Entries are the extensions (display name, or the number when no name is set)
plus optional static contacts, sorted by name.

| URL | Phones |
|-----|--------|
| `/phonebook/yealink.xml` (alias `fanvil.xml`) | Yealink, Fanvil |
| `/phonebook/snom.xml` | Snom |
| `/phonebook/grandstream/phonebook.xml` | Grandstream (server path `…/phonebook/grandstream`) |
| `/phonebook/phonebook.csv` | CSV import |

```toml
[proxy]
addons = ["phonebook"]

[addons.phonebook]
# path = "/phonebook"          # base path
# sip_auth = true              # HTTP Basic auth with an extension's SIP username/password
# allowed_ips = ["192.168.10.0/24"]  # only these clients may fetch at all
# tokens = ["at-least-16-chars-random"]  # ?token=… or /phonebook/t/<token>/…; needs allowed_ips
# require_tls = false          # refuse plain HTTP
# include_disabled = false     # also list extensions whose login is disabled
# title = "Phonebook"          # shown by Snom

# [[addons.phonebook.contacts]]
# name = "Reception"
# number = "03023125000"
```

Every request must authenticate; the directory is never public:

- **SIP credentials (default):** enter the URL in the phone's remote phonebook
  settings together with its own SIP username and password (HTTP Basic). The
  user must exist in the configured user backends and be enabled.
- **Token:** for provisioning templates without per-phone credentials. A token
  is accepted only from clients inside `allowed_ips` and must be at least 16
  characters; otherwise it is ignored. Tokens in URLs can end up in logs, so
  prefer SIP credentials where the phone supports them.
- `allowed_ips` restricts every request, also those with SIP credentials.
- Failed attempts count towards the `[security.bans]` threshold like SIP
  authentication failures, and banned addresses get `403`.
- Basic auth sends the password in clear text over HTTP; use HTTPS (and
  `require_tls = true`) when phones fetch the directory across untrusted networks.
  Behind a reverse proxy set `trust_forward_headers = true` so the client
  address and scheme are taken from the proxy headers.
## Provisioning Addon

Zero-touch configuration of desk phones: SIP accounts, BLF keys, remote
phonebook and feature-key sync. Phones are assigned by MAC address in the
console (**Provisioning**) and fetch `<path>/<vendor>/<file>`; point DHCP
option 66 (or the phone's auto-provisioning URL) at
`http://<pbx>:<http-port>/provision/<vendor>/`.

Phones with LAN and Wi-Fi fetch with their LAN MAC, even over Wi-Fi, so
assign that one; Wi-Fi-only phones use their Wi-Fi MAC. It is on the label.

| Vendor | Status | Lines | Files |
|--------|--------|-------|-------|
| Yealink (desk phones, AX83H Wi-Fi handset) | tested | 16 | `<mac>.boot`, `<mac>.cfg`, `y0000000000xx.cfg` |
| Snom | untested | 12 | `<mac>.xml`, `snom<model>.htm` |
| Grandstream | untested | 2 | `cfg<mac>.xml`, `cfg<mac>` |
| Fanvil | untested | 1 | `<mac>.cfg`, `f0<model>.cfg` |

Yealink phones find the URL through PnP, DHCP (custom option, then option
66, then 43) or the static setting in the phone (web UI: *Auto Provision →
Server URL*). Newer firmware (e.g. AX83H) asks for `<mac>.boot` first; the
addon answers it for assigned devices with an include of `<mac>.cfg`.
Every Yealink account gets *Caller ID Source = PAI-FROM*
(`account.X.cid_source = 2`), so after a transfer the phone shows the party
the PBX names in `P-Asserted-Identity` instead of the transferor.

Untested vendors follow the vendors' documentation; check the keys against
the admin guide of your model, or supply your own template.

```toml
[proxy]
addons = ["provisioning"]

[addons.provisioning]
# Required: only these networks may fetch configurations (LAN only).
# An empty list refuses every request.
allowed_ips = ["192.168.10.0/24"]
# path = "/provision"
# require_tls = false
# Minutes a device may fetch its first configuration without a password.
# setup_window_mins = 30
# SIP server/port written into the phone (default: the host the phone used
# to reach the provisioning URL, and [proxy] udp_port).
# sip_server = "pbx.example.lan"
# sip_port = 5060
# transport = "udp"            # udp | tcp | tls
# Remote phonebook (see the phonebook addon); the phone authenticates with
# the SIP credentials of its first line. {vendor} is replaced.
# phonebook_url = "http://pbx.example.lan:8080/phonebook/{vendor}.xml"
# phonebook_name = "Phonebook"
# Feature-key sync for DND / forwarding keys. Default: follows
# [proxy.feature_codes] key_sync; false keeps the keys local to the phone.
# feature_key_sync = true
# Yealink: pickup code a ringing BLF key dials before the extension.
# Default: [proxy] pickup_prefix; "" turns BLF pickup off.
# pickup_code = "**"
# Yealink: a BLF key pressed during a call: "blind" transfers at once,
# "attended" consults first, "new_call" only dials. Unset: the phone's default.
# blf_transfer = "blind"
# time_zone = "+1"
# time_zone_name = "Germany(Berlin)"
# ntp_server = "pool.ntp.org"
# language = "German"
# BLF keys without a per-device key layout: colleagues of the first line's
# departments, at most blf_max.
# blf_auto_department = true
# blf_max = 10
# Template overrides: <template_dir>/<vendor>.j2 (minijinja) replaces the
# built-in format; it receives lines, blf, phonebook, sip_host, ...
# template_dir = "config/provisioning"
# Phones re-fetch every N minutes, so console changes arrive without a
# reboot (unchanged files are skipped by the phone). 0 = power-on only.
# resync_interval_mins = 1440
# Yealink static.auto_provision.custom.protect: true keeps settings changed
# on the phone over provisioned ones; false lets the PBX win. Unset: the
# phone's default.
# protect_local_settings = false
```

The `<mac>.boot` file sets `overwrite_mode = 1`: a key or setting removed
in the console (e.g. a BLF key) returns to the factory default on the phone.

### Keys, custom settings and remote reload

**Keys per device.** By default a device gets BLF keys for the colleagues
of its first line's departments. Untick *Automatic BLF keys* in the device
dialog to set the keys yourself, in order: `BLF` (extension), `Speed dial`
(number), `Do not disturb` or `Unused`. An empty label takes the
extension's name or the number. On Yealink the keys follow the line keys;
Snom gets them as function keys. Grandstream and Fanvil keys are not
written.

**Custom settings** add vendor-specific settings without replacing the
built-in template: one block for every device of a vendor (section at the
bottom of the page) and one per device (device dialog), applied in that
order. They are written in the phone's own format and are minijinja
templates with the same values as a template override (`mac`, `lines`,
`keys`, `sip_host`, ...); every printed value is escaped for the format, so
a name cannot add settings.

* Yealink: a `key = value` line replaces the generated line of the same
  key, e.g. `lang.gui = English` or `static.security.user_password =
  user:<password>`.
* Snom: inserted before `</settings>`; wrap settings in `<phone-settings>`
  or `<functionKeys>`.
* Grandstream: P-values inserted before `</config>`.
* Fanvil: inserted before `<<END OF FILE>>`.

A syntax error is refused when saving. A template that fails while a phone
fetches its configuration is left out and logged; the phone still gets
the rest. **Preview** shows the configuration a device gets, with
passwords masked.

**Reload / Restart** send the phone a SIP `NOTIFY` with `Event: check-sync`
(`reboot=false` or `reboot=true`) to the registration of its first line.
Whether a phone restarts on `reboot=false` is its own setting (Yealink:
`sip.notify_reboot_enable`, which a custom setting can set). The console
reports whether the phone accepted, refused, did not answer or is not
registered.

### Security

The configuration contains SIP passwords:

* Only clients inside `allowed_ips` are served; only assigned MACs get a
  configuration (others: 404).
* Adding a device or **Allow setup** opens a setup window
  (`setup_window_mins`). In it, the phone may fetch once without
  credentials; that delivery writes a random per-device provisioning
  password into the phone (`static.auto_provision.server.*` on Yealink).
  Every later fetch must authenticate with it (HTTP Basic, user = MAC),
  and the first such fetch closes the window.
* Missed the window, or the phone was reset? Click **Allow setup** again:
  it clears the device password, so the phone can set up afresh.
* Wrong passwords count towards `[security.bans]`; banned sources are
  refused. Fetches are logged (time, IP, User-Agent shown in the console).
* Use `require_tls = true` when phones fetch over HTTPS.

## Wholesale Addon
Enable the addon in the proxy configuration.

```toml
[proxy]
addons = ["wholesale"]
```

## Cluster Configuration

Multi-node clustering for high availability. Each node lists **every**
node (including itself — self-resolution matches the local listener
against this list).

```toml
[cluster]
session_registry_backend = "db"   # "db" (default; shared PostgreSQL/MySQL),
                                   # "memory", or "noop"/"disabled"
session_registry_ttl_secs = 3600      # crashed-node reclaim window
session_registry_heartbeat_secs = 30  # per-node batch refresh interval

[[cluster.peers]]
addr = "10.0.0.1"
sip_port = 5060
ami_port = 8080

[[cluster.peers]]
addr = "10.0.0.2"
sip_port = 5060
ami_port = 8080
```

The session registry answers "which node owns call X". Every session
registers its owning node at birth (RAII unregister on hangup); console
and cc REST call commands consult it to forward control requests to the
node hosting the session, with a fan-out to all peers as the fallback.
`GET {ami_path}/cluster/session_owner/{call_id}` resolves a call's owner
(commerce builds).

## Commercial Licenses

Map commercial addons to named license keys.

```toml
[licenses]
[licenses.addons]
wholesale         = "enterprise"
voicemail         = "basic"
ivr_editor        = "enterprise"

[licenses.keys]
enterprise = "LICENSE-KEY-XXXX-XXXX-XXXX"
basic      = "LICENSE-KEY-YYYY-YYYY-YYYY"
```

## RWI (Real-time WebSocket Interface)

Configuration for the RWI subsystem, which provides JSON-over-WebSocket call
control. RWI is enabled whenever a `[rwi]` section is present. See
[RWI Protocol](../rwi.md) for the full protocol reference.

```toml
[rwi]
max_connections = 2000
max_calls_per_connection = 200
orphan_hold_secs = 30
originate_rate_limit = 10

# API tokens for RWI access
[[rwi.tokens]]
token = "my-static-token"
scopes = ["call", "session", "media", "record", "conference", "queue"]
```

## RWI Webhook (`[rwi_webhook]`)

Top-level webhook for RWI real-time events (call started, call ended, media recorded, etc.). Uses the same structure as `[proxy.locator_webhook]`.

```toml
[rwi_webhook]
url = "https://events.example.com/rwi"
events = ["call.started", "call.ended", "media.recorded"]
headers = { "Authorization" = "Bearer token123" }
timeout_ms = 5000
```
