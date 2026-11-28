// Thin wrapper over the capability-gated `velvet:provider/http` host import.
//
// Plugins never see credentials: they only name an `auth-slot` and the
// Velvet host injects the secret on its side, for the slot's own domain only.

///|
pub let default_timeout_ms : UInt = 2800

///|
pub fn request(
  method_ : String,
  url : String,
  slot~ : String? = None,
  headers~ : Array[(String, String)] = [],
  body~ : String? = None,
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
fn snippet(text : String) -> String {
  if text.length() > 160 {
    text.substring(end=160)
  } else {
    text
  }
}

///|
/// Perform a request and decode a JSON body. Non-2xx responses become errors
/// that carry a short body snippet (the host already redacted any secrets).
pub fn fetch_json(
  method_ : String,
  url : String,
  slot~ : String? = None,
  headers~ : Array[(String, String)] = [],
  body~ : String? = None,
  timeout_ms~ : UInt = default_timeout_ms,
) -> Result[Json, String] {
  let resp = match request(method_, url, slot~, headers~, body~, timeout_ms~) {
    Ok(r) => r
    Err(e) => return Err(e)
  }
  let text = body_text(resp)
  if resp.status < 200U || resp.status >= 300U {
    return Err("HTTP \{resp.status}: \{snippet(text)}")
  }
  if text.trim().is_empty() {
    return Ok(Json::null())
  }
  parse_json(text)
}

///|
pub fn get_json(
  url : String,
  slot~ : String? = None,
  headers~ : Array[(String, String)] = [],
  timeout_ms~ : UInt = default_timeout_ms,
) -> Result[Json, String] {
  fetch_json("GET", url, slot~, headers~, timeout_ms~)
}

///|
pub fn post_form(
  url : String,
  form : Array[(String, String)],
  slot~ : String? = None,
  timeout_ms~ : UInt = default_timeout_ms,
) -> Result[Json, String] {
  fetch_json(
    "POST",
    url,
    slot~,
    headers=[("content-type", "application/x-www-form-urlencoded")],
    body=Some(form_encode(form)),
    timeout_ms~,
  )
}
