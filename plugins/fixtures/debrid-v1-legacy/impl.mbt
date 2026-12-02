// The v1 identity intentionally collides with the v2 probe. The host
// must prefer the supported higher ABI regardless of filename order.

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "realdebrid",
    name: "Legacy debrid fixture",
    version: "0.0.1",
    roles: ["debrid"],
    allowed_hosts: [],
  }
}

///|
pub fn check_cache(hashes : Array[String]) -> Result[Array[Bool], String] {
  Ok(Array::make(hashes.length(), false))
}

///|
pub fn resolve(
  _hash : String,
  _file_idx : UInt?,
  _season : UInt?,
  _episode : UInt?,
) -> Result[@types.ResolvedStream, String] {
  Err("fixture cache miss")
}
