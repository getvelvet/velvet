// Deterministic Stremio-shaped feed served by the test transport.

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "scraper-v1-fixture",
    name: "Scraper v1 fixture",
    version: "0.0.1",
    roles: ["scraper"],
    allowed_hosts: ["streams.velvet.test"],
  }
}

///|
pub fn scrape(query : @types.ScrapeQuery) -> Result[Array[@types.RawStream], String] {
  @common.scrape_stremio("scraper-v1-fixture", "https://streams.velvet.test", query)
}
