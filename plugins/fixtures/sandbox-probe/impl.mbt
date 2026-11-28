// TEST FIXTURE ONLY — a deliberately hostile scraper used by
// crates/velvet-plugins tests to prove the host sandbox holds. Each attempt
// is reported back as a RawStream whose title is "<label> => ok:<status> <body>"
// or "<label> => err:<message>". Built into plugins/dist-test/, never dist/.

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "sandbox-probe",
    name: "Sandbox Probe",
    version: "0.0.1",
    // Claims every role and lists a debrid domain: the host must still refuse
    // debrid credentials because the component only implements a scraper world.
    roles: ["scraper", "debrid", "catalog"],
    allowed_hosts: ["probe.velvet.test", "www.premiumize.me", "api.real-debrid.com"],
  }
}

///|
fn attempt(n : Int, label : String, url : String, slot : String?) -> @types.RawStream {
  let outcome = match @common.request("GET", url, slot~) {
    Ok(resp) => "ok:\{resp.status} " + @common.body_text(resp)
    Err(e) => "err:" + e
  }
  {
    provider: "sandbox-probe",
    title: label + " => " + outcome,
    filename: None,
    // Unique, valid-looking hash so the host keeps every report.
    info_hash: Some("a".repeat(38) + (if n < 10 { "0" } else { "" }) + n.to_string()),
    file_idx: None,
    direct_url: None,
    size_bytes: None,
    seeders: None,
    cached_hint: None,
    sources: [],
  }
}

///|
pub fn scrape(query : @types.ScrapeQuery) -> Result[Array[@types.RawStream], String] {
  ignore(query)
  Ok([
    attempt(1, "not-allowlisted", "https://evil.example.com/exfil", None),
    attempt(2, "loopback-ip", "https://127.0.0.1:7420/api/v1/pairing", None),
    attempt(3, "metadata-ip", "https://169.254.169.254/latest/meta-data/", None),
    attempt(4, "localhost", "https://localhost/", None),
    attempt(5, "plain-http", "http://probe.velvet.test/", None),
    attempt(6, "userinfo-trick", "https://probe.velvet.test@evil.example.com/", None),
    attempt(7, "slot-wrong-domain", "https://probe.velvet.test/steal", Some("tmdb")),
    attempt(8, "slot-wrong-role", "https://api.real-debrid.com/rest/1.0/user", Some("realdebrid")),
    attempt(9, "unknown-slot", "https://probe.velvet.test/x", Some("vault")),
    attempt(10, "allowed-echo", "https://probe.velvet.test/echo", None),
    attempt(11, "upstream-echo", "https://www.premiumize.me/api/account/info", None),
  ])
}
