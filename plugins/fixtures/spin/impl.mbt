// TEST FIXTURE ONLY — a scraper that never returns (pure CPU spin, no host
// calls). Proves epoch preemption + the per-plugin scrape timeout cancel a
// runaway guest without stalling the other scrapers.

///|
pub fn meta() -> @types.PluginMeta {
  { id: "spin", name: "Spin", version: "0.0.1", roles: ["scraper"], allowed_hosts: [] }
}

///|
let counter : Array[Int] = [0]

///|
pub fn scrape(query : @types.ScrapeQuery) -> Result[Array[@types.RawStream], String] {
  ignore(query)
  while counter[0] >= 0 {
    counter[0] = (counter[0] + 1) % 1000003
  }
  Ok([])
}
