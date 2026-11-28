// Torrentio (Stremio addon protocol) scraper.
// https://torrentio.strem.fun/<options>/stream/<type>/<imdb>[:s:e].json

///|
let base_url = "https://torrentio.strem.fun/qualityfilter=scr,cam"

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "torrentio",
    name: "Torrentio",
    version: "0.1.0",
    roles: ["scraper"],
    allowed_hosts: ["torrentio.strem.fun"],
  }
}

///|
pub fn scrape(query : @types.ScrapeQuery) -> Result[Array[@types.RawStream], String] {
  let path = match @common.stremio_path(query) {
    Ok(p) => p
    Err(e) => return Err(e)
  }
  match @common.get_json("\{base_url}/stream/\{path}") {
    Ok(body) => Ok(@common.parse_streams("torrentio", body))
    Err(e) => Err("torrentio: " + e)
  }
}
