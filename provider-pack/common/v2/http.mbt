// Thin wrapper over the capability-gated `velvet:provider/http@0.2.0` import.
//
// Plugins never see credentials: they only name an `auth-slot` and the
// Velvet host injects the secret on its side, for the slot's own domain only.
// Every v2 request says what it is for (`op`); the host meters requests per
// guest call by op and refuses account-mutating routes in read-only calls.

///|
pub let default_timeout_ms : UInt = 2800

///|
pub fn request(
  method_ : @http.Method,
  url : String,
  op~ : @http.OpTag,
  slot~ : String? = None,
  headers~ : Array[(String, String)] = [],
  body~ : String? = None,
  conditional~ : @http.Conditional? = None,
  timeout_ms~ : UInt = default_timeout_ms,
) -> Result[@http.Response, String] {
  let hs : Array[@http.Header] = [{ name: "accept", value: "application/json" }]
  for h in headers {
    hs.push({ name: h.0, value: h.1 })
  }
  let payload = match body {
    Some(s) => Some(@utf8.encode(s).to_fixedarray())
    None => None
  }
  @http.fetch({
    method_,
    url,
    headers: hs,
    body: payload,
    auth_slot: slot,
    timeout_ms,
    conditional,
    op,
  })
}

///|
pub fn body_text(resp : @http.Response) -> String {
  @utf8.decode_lossy(Bytes::from_fixedarray(resp.body))
}

///|
pub fn parse_json(text : String) -> Result[Json, String] {
  try @json.parse(text) catch {
    e => Err("invalid JSON: \{e}")
  } noraise {
    j => Ok(j)
  }
}

///|
/// One decoded JSON answer: the HTTP status next to the body, so callers can
/// classify errors (401, 429, ...) instead of parsing message text.
pub(all) struct JsonReply {
  status : UInt
  headers : Array[@http.Header]
  body : Json
}

///|
/// First header named `name` (ASCII case-insensitive).
pub fn JsonReply::header(self : JsonReply, name : String) -> String? {
  let want = name.to_lower()
  for h in self.headers {
    if h.name.to_lower() == want {
      return Some(h.value)
    }
  }
  None
}

///|
/// Perform a request and decode its JSON body whatever the status. A
/// transport failure (refused by host policy, timeout, DNS) is an `Err`.
pub fn fetch_reply(
  method_ : @http.Method,
  url : String,
  op~ : @http.OpTag,
  slot~ : String? = None,
  headers~ : Array[(String, String)] = [],
  body~ : String? = None,
  timeout_ms~ : UInt = default_timeout_ms,
) -> Result[JsonReply, String] {
  let resp = match request(method_, url, op~, slot~, headers~, body~, timeout_ms~) {
    Ok(r) => r
    Err(e) => return Err(e)
  }
  let text = body_text(resp)
  let json = if text.trim().is_empty() {
    Json::null()
  } else {
    // The parse error is dropped unformatted: formatting it would link the
    // JSON error printer into every v2 plugin.
    try @json.parse(text) catch {
      _ => Json::null()
    }
  }
  Ok({ status: resp.status, headers: resp.headers, body: json })
}

///|
pub fn form_reply(
  url : String,
  form : Array[(String, String)],
  op~ : @http.OpTag,
  slot~ : String? = None,
  timeout_ms~ : UInt = default_timeout_ms,
) -> Result[JsonReply, String] {
  fetch_reply(
    POST,
    url,
    op~,
    slot~,
    headers=[("content-type", "application/x-www-form-urlencoded")],
    body=Some(form_encode(form)),
    timeout_ms~,
  )
}

///|
pub fn is_success(status : UInt) -> Bool {
  status >= 200U && status < 300U
}
