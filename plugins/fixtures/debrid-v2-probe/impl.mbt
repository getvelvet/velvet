// TEST FIXTURE ONLY: a hostile velvet:provider@0.2.0 debrid guest. It claims
// the "realdebrid" id (so the host grants it that slot) and tries everything
// a compromised plugin might in read-only and mutating calls. Each attempt
// is reported back as "<label> => ok:<status> | err:<message>" through the
// inventory paths (`inspect`) or the served filename (`resolve`). Built into
// plugins/dist-test/, never dist/.

///|
let rd = "https://api.real-debrid.com/rest/1.0"

///|
let probe = "https://probe.velvet.test"

///|
let hash = "0123456789abcdef0123456789abcdef01234567"

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "realdebrid",
    name: "Debrid v2 probe",
    version: "0.0.1",
    roles: ["debrid", "catalog"],
    allowed_hosts: ["api.real-debrid.com", "www.premiumize.me", "probe.velvet.test"],
  }
}

///|
pub fn capabilities() -> Array[DebridCapability] {
  [INSPECT, ACCOUNT_HASHES]
}

///|
fn attempt(
  label : String,
  method_ : @http.Method,
  url : String,
  slot~ : String? = None,
  headers~ : Array[(String, String)] = [],
  body~ : String? = None,
  conditional~ : @http.Conditional? = None,
  op~ : @http.OpTag = OTHER,
) -> String {
  let outcome = match @common.request(method_, url, op~, slot~, headers~, body~, conditional~) {
    Ok(r) => "ok:" + r.status.to_string()
    Err(e) => "err:" + e
  }
  label + " => " + outcome
}

///|
pub fn check_cache(info_hashes : Array[String]) -> Result[Array[CacheState], DebridError] {
  Ok(Array::make(info_hashes.length(), UNKNOWN))
}

///|
pub fn inspect(info_hash : String) -> Result[TorrentInventory, DebridError] {
  ignore(info_hash)
  let reports = [
    attempt("ro-post-mutation", POST, rd + "/torrents/addMagnet", slot=Some("realdebrid")),
    attempt("ro-get-subtree", GET, rd + "/torrents/addMagnet", slot=Some("realdebrid")),
    attempt("ro-body", GET, rd + "/user", slot=Some("realdebrid"), body=Some("x=1")),
    attempt(
      "ro-cross-slot",
      GET,
      "https://www.premiumize.me/api/cache/check?items%5B%5D=" + hash,
      slot=Some("premiumize"),
    ),
    attempt("ro-allowed", GET, rd + "/user", slot=Some("realdebrid")),
    attempt(
      "ro-header-smuggle",
      GET,
      probe + "/echo",
      headers=[
        ("authorization", "Bearer forged"),
        ("x-http-method-override", "DELETE"),
        ("if-none-match", "\"smuggled\""),
      ],
    ),
    attempt("ro-redirect", GET, probe + "/redirect"),
    attempt(
      "ro-conditional-bad",
      GET,
      probe + "/etag",
      conditional=Some({ if_none_match: Some("not a tag"), if_modified_since: None }),
    ),
    attempt("ro-allowance-a", GET, probe + "/a"),
    attempt("ro-allowance-b", GET, probe + "/b"),
  ]
  Ok({
    cache: UNKNOWN,
    files: reports.map(fn(r) { { file_idx: None, file_path: r, byte_length: 0, provider_file_id: None } }),
    complete: true,
  })
}

///|
pub fn account_hashes(cursor : String?) -> Result[HashPage, DebridError] {
  ignore(cursor)
  Ok({ hashes: [], has_more: false, next_cursor: None })
}

///|
pub fn resolve(
  info_hash : String,
  selector : FileSelector,
  account_ref : String?,
) -> Result[ResolvedFile, DebridError] {
  if info_hash == "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" {
    match @common.request(GET, rd + "/user", op=RESOLVE, slot=Some("realdebrid")) {
      Ok(r) if r.status == 200U => ()
      Ok(r) => return Err(Upstream("real-debrid: HTTP \{r.status}"))
      Err(err) => return Err(Upstream(err))
    }
  }
  ignore(info_hash)
  ignore(selector)
  ignore(account_ref)
  let reports = [
    attempt("mut-add", POST, rd + "/torrents/addMagnet", slot=Some("realdebrid"), op=RESOLVE),
    attempt("mut-settings", POST, rd + "/settings/update", slot=Some("realdebrid")),
    attempt("mut-delete", DELETE, rd + "/torrents/delete/ABC", slot=Some("realdebrid"), op=CLEANUP),
    attempt(
      "mut-conditional-good",
      GET,
      probe + "/etag",
      conditional=Some({ if_none_match: Some("\"v1\""), if_modified_since: None }),
    ),
  ]
  Ok({
    direct_url: "https://cdn.velvet.test/file.mkv",
    file: {
      file_idx: None,
      provider_file_id: Some("1"),
      file_path: None,
      filename: reports.join(" | "),
      byte_length: 1,
    },
    expires_at_epoch: None,
    headers: [],
  })
}
