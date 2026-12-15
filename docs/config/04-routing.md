# Routing

Routing determines how calls are processed. 

## Static Routes (`[[proxy.routes]]`)
Defined in TOML. Evaluated in order of `priority` (higher first), then definition order.

```toml
[[proxy.routes]]
name = "Internal Calls"
priority = 100
direction = "any" # inbound, outbound, any

# Match Conditions (Regex supported)
[proxy.routes.match]
"to.user" = "^10[0-9]{2}$"
# "from.host" = "internal.net"
# "header.X-My-Header" = "secret"

# Optional Rewrites
[proxy.routes.rewrite]
"to.host" = "127.0.0.1"

# Action fields are flattened into the route:
# action = "forward"
# dest = "trunk-name"
# select = "sequential"
```

### Route Rule Fields

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `name` | string | required | Route name |
| `description` | string | `""` | Optional description |
| `priority` | int | `0` | Evaluation order (higher = first) |
| `source_trunks` | [string] | `[]` | Match only if call arrived via these trunk names |
| `source_trunk_ids` | [int] | `[]` | Match only if call arrived via these trunk IDs |
| `match` | table | required | Match conditions (regex on SIP fields) |
| `rewrite` | table | none | Optional SIP header/user/host rewrites |
| `codecs` | [string] | `[]` | Restrict allowed codecs for this route |
| `disable_ice_servers` | bool | `false` | Disable ICE for this route |
| `policy` | string | none | Billing policy reference |
| `disabled` | bool | `false` | Disable route without removing it |
| *flattened action fields* | — | — | See RouteAction below |

### RouteAction Fields

Flattened into the route (not nested under `[proxy.routes.action]`).

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `action` | string | `""` | `forward`, `reject`, `queue`, `app`, or omitted for local |
| `dest` | string | none | Target trunk or SIP URI (for `forward`) |
| `select` | string | `"rr"` | Target selection: `"rr"` (round-robin), `"sequential"`, `"parallel"` |
| `hash_key` | string | none | Consistent hashing key for destination selection |
| `reject` | table | none | Rejection for the `reject` action, e.g. `{ code = 486, reason = "Busy Here" }`: SIP status code and optional reason phrase. Without it the call is rejected with `403` |
| `queue` | string | none | Queue name for `queue` action |
| `app` | string | none | Application name (e.g., `"ivr"`) |
| `app_params` | table | none | Application-specific parameters (JSON) |
| `auto_answer` | bool | `true` | Auto-answer the call before routing to app |
| `busy_wait` | table | none | Busy-wait (camp-on) policy for forward routes — see below |

### Forwarding Example
Forward specific prefix to a trunk.

```toml
[[proxy.routes]]
name = "Outbound US"
priority = 10

[proxy.routes.match]
"to.user" = "^1[2-9][0-9]{9}$"

# Route action fields are flattened:
action = "forward"
dest = "provider-trunk" # Name of a defined trunk
select = "sequential"
```

### Outside Line Prefix and Emergency Calls
If callers dial a prefix for an outside line (here `0`), strip it in the route.
This example is for numbering plans that already use an emergency number as an
extension: `112` rings extension 112, and only `0112` reaches the emergency
service. Otherwise, match `^0?(110|112)$` so that both `112` and `0112` reach
the emergency service.

```toml
# Emergency calls need the outside line prefix: 0110 / 0112 -> 110 / 112
[[proxy.routes]]
name = "emergency"
priority = 1000
dest = "pstn-trunk"
[proxy.routes.match]
"to.user" = "^0(110|112)$"
[proxy.routes.rewrite]
"to.user" = "{1}"

# All other outside calls
[[proxy.routes]]
name = "outside-line"
priority = 10
dest = "pstn-trunk"
[proxy.routes.match]
"to.user" = "^0(.+)$"
[proxy.routes.rewrite]
"to.user" = "{1}"
```

| Dialled | Result |
|---------|--------|
| `0112` | route `emergency`, the trunk gets `112` |
| `112` | no route: extension 112, or rejected if it does not exist |
| `003023125112` | route `outside-line`, the trunk gets `03023125112` |

Notes:
- Leave `[proxy.emergency]` unset with these routes. It sends the bare numbers
  in its list to `emergency_trunk`, even if an extension has the same number.
- Without an outside line prefix, match `^(110|112)$` instead.
- Keep the `emergency` priority above every other route, including `reject`
  routes.
- A trunk at its `max_calls` or `max_cps` limit also rejects emergency calls.
  Point the `emergency` route to a separate trunk entry without limits.
- Agree a test call with your provider before relying on these routes.

**Other countries** need other numbers. The example above is for Germany.

| Country | Emergency numbers |
|---------|-------------------|
| Germany | `110` police, `112` fire and ambulance |
| China | `110` police, `119` fire, `120` ambulance, `122` traffic accidents |
| USA | `911` |

For China, replace the `emergency` route:

```toml
# China: 0110 / 0119 / 0120 / 0122 -> 110 / 119 / 120 / 122
[[proxy.routes]]
name = "emergency"
priority = 1000
dest = "pstn-trunk"
[proxy.routes.match]
"to.user" = "^0(110|119|120|122)$"
[proxy.routes.rewrite]
"to.user" = "{1}"
```

In the USA, 47 CFR § 9.16 (Kari's Law) requires phone systems installed after
February 16, 2020 to accept `911` without a prefix, so the prefix must be
optional and no extension may be `911`. The rules also require a notification
to staff on 911 calls and a dispatchable location; these routes provide neither.
With the usual prefix `9`, use these two
routes. The `emergency` priority matters here, because `911` also matches
`outside-line`:

```toml
# USA: 911 and 9911 -> 911
[[proxy.routes]]
name = "emergency"
priority = 1000
dest = "pstn-trunk"
[proxy.routes.match]
"to.user" = "^9?(911)$"
[proxy.routes.rewrite]
"to.user" = "{1}"

# All other outside calls, outside line prefix 9
[[proxy.routes]]
name = "outside-line"
priority = 10
dest = "pstn-trunk"
[proxy.routes.match]
"to.user" = "^9(.+)$"
[proxy.routes.rewrite]
"to.user" = "{1}"
```

**Calls from the provider** pass the same routes. If the provider sends your own
number as `03023125112`, `outside-line` would match and send the call back out.
Add routes that apply only to calls from the trunk, with a priority between
`outside-line` and `emergency`:

```toml
# Calls from the provider to 030 23125-xxx, in any number format -> extension xxx
[[proxy.routes]]
name = "inbound"
priority = 200
source_trunks = ["pstn-trunk"]
[proxy.routes.match]
"to.user" = "^(?:\\+49|0049|0)3023125([1-9][0-9]{2})$"
[proxy.routes.rewrite]
"to.user" = "{1}"

# Never send any other call from the provider back out
[[proxy.routes]]
name = "inbound-unknown"
priority = 100
source_trunks = ["pstn-trunk"]
action = "reject"
reject = { code = 404, reason = "Not Found" }
[proxy.routes.match]
"to.user" = ".*"
```

- Replace `3023125` and the extension length with your own number range, and
  check which format your provider sends in the `To` header.
- `source_trunks` needs the `acl` module (on by default) and the provider's IP
  addresses in the trunk's `inbound_hosts`. Host names are not resolved.
- If emergency calls use a separate trunk entry to the same provider, set
  `direction = "outbound"` on it. Otherwise a call from the provider may be
  assigned to that entry, and these routes would not match.

### Queue Route
Send traffic to a call queue.

```toml
[[proxy.routes]]
name = "Support Line"

[proxy.routes.match]
"to.user" = "support"

# Route action fields are flattened:
action = "queue"
queue = "support-queue" # Name of queue config
```

### Busy-Wait Route (camp-on)
When a dest-less forward route targets a local extension, the extension's
registered contact is dialed directly. Adding a `[busy_wait]` table enables
camp-on: when the extension rejects with **486 Busy**, the caller is parked
with looping hold audio (183 early media) and the extension is re-dialed every
`retry_interval_secs`. Once the extension becomes free the call connects
automatically; when `max_wait_secs` elapses the caller is rejected with 486
(the configured busy tone from `[proxy.audio_profile]` plays first, e.g. the
Chinese `sounds/failure-busy-zh.wav` announcement).

```toml
[[proxy.routes]]
name = "busy-wait-1001"
priority = 10

[proxy.routes.match]
"to.user" = "1001"

[proxy.routes.busy_wait]
enabled = true            # default true; set false to disable without deleting the table
max_wait_secs = 60        # total wait budget; 0 = wait indefinitely
retry_interval_secs = 5   # delay between re-dial attempts (minimum 1s)
hold_audio = "sounds/phone-calling.wav"  # optional; default MOH audio
```

Notes:
- Only **486 Busy** triggers camp-on. Other failures (offline/no-answer) still
  reject immediately with their configured failure tone.
- A non-busy failure during the wait (the extension goes offline, errors …)
  ends the wait and rejects with that status.
- If the caller hangs up while waiting, the session ends immediately (no
  further re-dials, no leaked state).

## HTTP Dynamic Router (`proxy.http_router`)
Ask an external service for routing instructions per call. 

Management and testing of the HTTP Router are available in the **Web Console** (**Settings > Proxy Settings**). The "Test router" button sends a sample INVITE payload to your service to ensure it responds with a valid routing JSON.

```toml
[proxy.http_router]
url = "http://route-engine/decision"
timeout_ms = 500
fallback_to_static = true # If HTTP fails, use static routes
headers = { "X-Api-Key" = "secret" }
```

### Protocol Details

**Request Payload (JSON POST):**
```json
{
  "call_id": "...",
  "from": "sip:alice@...",
  "to": "sip:bob@...",
  "source_addr": "1.2.3.4:5060",
  "direction": "internal",
  "method": "INVITE",
  "uri": "sip:1001@example.com",
  "headers": {
    "User-Agent": "Linphone/...",
    "X-Custom-Info": "..."
  },
  "body": ""
}
```

**Response Payload (JSON):**
| Field | Type | Description |
|-------|------|-------------|
| `action` | string | `forward`, `reject`, `abort`, `not_handled`, `spam` |
| `targets` | [string] | List of SIP URIs (required for `forward`) |
| `strategy`| string | `sequential` or `parallel` (default `sequential`) |
| `status` | int | SIP Status Code (for `reject`, `abort`, default `403`) |
| `reason` | string | Reason phrase (for `reject`, `abort`, `spam`) |
| `record` | bool | Whether to record this call |
| `timeout`| int | Maximum call duration in seconds (default: 3600) |
| `max_ring_time`| int | Max ring time in seconds for call setup/ringback phase. `0` or unset disables the ring timeout (ring until answered or cancelled). No clamping is applied. Overrides the global `[proxy] max_ring_time` and the route/trunk value |
| `rtp_timeout` | int | RTP timeout per direction in seconds — if no audio received on either direction for this duration, call is terminated. Overrides proxy-level `rtp_timeout`. Set to `0` to disable. (default: uses proxy config, 30s) |
| `media_proxy` | string | Media proxy mode: `auto`, `all`, `none`, `nat` |
| `headers` | object | Custom SIP headers to add to the outgoing INVITE (key-value) |
| `caller` | string | Caller override for the callee leg (From header). Accepts a full SIP URI (`sip:88888888@pbx.example.com`), a `user@host` shorthand, or a bare user qualified with the caller's realm. Omit to keep the authenticated caller. An unparseable value fails the call with `500 Server Internal Error` |
| `with_original_headers` | bool | Per-route override of the header passthrough, in both directions (original INVITE → callee INVITE, callee 18x/200 → caller): `true` copies all custom headers (unparsed `X-`/`P-` headers such as `X-Smart2Agent` or `P-Early-Media`) (equivalent to `header_passthrough.mode = "all"`); `false` copies none. When omitted, the internal-vs-trunk resolution applies — internal destinations copy all custom headers, external trunks per their `header_passthrough` config (default: none). Standard SIP headers are never copied. |
| `extensions` | object | Custom key-value pairs stored in the dialplan (useful for CDRs) |

### Python Example (Flask)
```python
from flask import Flask, request, jsonify

app = Flask(__name__)

@app.route("/decision", methods=["POST"])
def route_call():
    data = request.json
    call_to = data.get("to", "")
    
    # Custom business logic: route 1xxx to internal extensions
    if "sip:1" in call_to:
        return jsonify({
            "action": "forward",
            "targets": [call_to.replace("sip:", "sip:ext_")],
            "strategy": "sequential",
            "record": True,
            "media_proxy": "all",  # Force media proxy
            "headers": {
                "X-Custom-Info": "Routed-By-Python"
            },
            "extensions": {
                "account_id": "ACC123",
                "customer_tier": "gold"
            }
        })
    
    # Reject everything else
    return jsonify({
        "action": "reject",
        "status": 403,
        "reason": "Forbidden"
    })

if __name__ == "__main__":
    app.run(port=5000)
```
