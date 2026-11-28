// Small, forgiving JSON accessors. Upstream APIs are inconsistent about
// numbers-as-strings and missing fields, so every accessor returns an Option.

///|
pub fn get(j : Json, key : String) -> Json? {
  match j {
    Object(m) => m.get(key)
    _ => None
  }
}

///|
pub fn path(j : Json, keys : Array[String]) -> Json? {
  let mut cur = j
  for k in keys {
    match get(cur, k) {
      Some(v) => cur = v
      None => return None
    }
  }
  Some(cur)
}

///|
pub fn as_str(j : Json) -> String? {
  match j {
    String(s) => if s.is_empty() { None } else { Some(s) }
    _ => None
  }
}

///|
pub fn as_num(j : Json) -> Double? {
  match j {
    Number(n, ..) => Some(n)
    String(s) =>
      try @string.parse_double(s) catch {
        _ => None
      } noraise {
        n => Some(n)
      }
    _ => None
  }
}

///|
pub fn as_arr(j : Json) -> Array[Json] {
  match j {
    Array(a) => a
    _ => []
  }
}

///|
pub fn get_str(j : Json, key : String) -> String? {
  match get(j, key) {
    Some(v) => as_str(v)
    None => None
  }
}

///|
pub fn get_num(j : Json, key : String) -> Double? {
  match get(j, key) {
    Some(v) => as_num(v)
    None => None
  }
}

///|
pub fn get_arr(j : Json, key : String) -> Array[Json] {
  match get(j, key) {
    Some(v) => as_arr(v)
    None => []
  }
}

///|
pub fn get_bool(j : Json, key : String) -> Bool? {
  match get(j, key) {
    Some(True) => Some(true)
    Some(False) => Some(false)
    _ => None
  }
}

///|
pub fn get_u64(j : Json, key : String) -> UInt64? {
  match get_num(j, key) {
    Some(n) => if n >= 0.0 { Some(n.to_uint64()) } else { None }
    None => None
  }
}

///|
pub fn get_uint(j : Json, key : String) -> UInt? {
  match get_num(j, key) {
    Some(n) => if n >= 0.0 { Some(n.to_uint()) } else { None }
    None => None
  }
}

///|
pub fn num_to_float(n : Double?) -> Float? {
  match n {
    Some(v) => Some(Float::from_double(v))
    None => None
  }
}
