// Comet (Stremio addon protocol) scraper in torrent-only mode: the base64
// path segment is Comet's config with debridService="torrent", so Comet
// returns raw info-hashes and Velvet's own debrid plugins do the resolving.
// Url-only entries (instance notices / playback proxies) are dropped.

///|
let base_url = "https://comet.elfhosted.com/eyJtYXhSZXN1bHRzUGVyUmVzb2x1dGlvbiI6MCwibWF4U2l6ZSI6MCwiY2FjaGVkT25seSI6ZmFsc2UsInJlbW92ZVRyYXNoIjp0cnVlLCJyZXN1bHRGb3JtYXQiOlsiYWxsIl0sImRlYnJpZFNlcnZpY2UiOiJ0b3JyZW50IiwiZGVicmlkQXBpS2V5IjoiIiwiZGVicmlkU3RyZWFtUHJveHlQYXNzd29yZCI6IiIsImxhbmd1YWdlcyI6eyJyZXF1aXJlZCI6W10sImV4Y2x1ZGUiOltdLCJwcmVmZXJyZWQiOltdfSwicmVzb2x1dGlvbnMiOnt9LCJvcHRpb25zIjp7InJlbW92ZV9yYW5rc191bmRlciI6LTEwMDAwMDAwMDAwLCJhbGxvd19lbmdsaXNoX2luX2xhbmd1YWdlcyI6ZmFsc2UsInJlbW92ZV91bmtub3duX2xhbmd1YWdlcyI6ZmFsc2V9fQ=="

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "comet",
    name: "Comet",
    version: "0.1.0",
    roles: ["scraper"],
    allowed_hosts: ["comet.elfhosted.com"],
  }
}

///|
pub fn scrape(query : @types.ScrapeQuery) -> Result[Array[@types.RawStream], String] {
  let path = match @common.stremio_path(query) {
    Ok(p) => p
    Err(e) => return Err(e)
  }
  match @common.get_json("\{base_url}/stream/\{path}") {
    Ok(body) => Ok(@common.parse_streams("comet", body, require_hash=true))
    Err(e) => Err("comet: " + e)
  }
}
