// Torz (StremThru crowdsourced torrent index, Stremio addon protocol).
// The config segment selects the keyless P2P store so Torz returns plain
// info-hashes; Velvet's debrid plugins handle cache checks and resolving.
// MediaFusion speaks the same stream format and can be pointed at by
// swapping base_url + allowed_hosts.

///|
let base_url = "https://stremthru.13377001.xyz/stremio/torz/eyJzdG9yZXMiOlt7ImMiOiJwMnAiLCJ0IjoiIn1dfQ=="

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "torz",
    name: "Torz",
    version: "0.1.0",
    roles: ["scraper"],
    allowed_hosts: ["stremthru.13377001.xyz"],
  }
}

///|
pub fn scrape(query : @types.ScrapeQuery) -> Result[Array[@types.RawStream], String] {
  @common.scrape_stremio("torz", base_url, query)
}
