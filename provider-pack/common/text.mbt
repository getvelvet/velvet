// String helpers shared by catalog, scraper, and debrid plugins.

///|
fn hex_digit(n : Int) -> Char {
  let digits = "0123456789ABCDEF"
  digits.get_char(n).unwrap_or('0')
}

///|
/// RFC 3986 percent-encoding of everything outside the unreserved set.
pub fn url_encode(s : String) -> String {
  let sb = StringBuilder::new()
  let bytes = @utf8.encode(s)
  for b in bytes {
    let c = b.to_int()
    let unreserved = (c >= 0x41 && c <= 0x5A) ||
      (c >= 0x61 && c <= 0x7A) ||
      (c >= 0x30 && c <= 0x39) ||
      c == 0x2D ||
      c == 0x2E ||
      c == 0x5F ||
      c == 0x7E
    if unreserved {
      sb.write_char(Int::unsafe_to_char(c))
    } else {
      sb.write_char('%')
      sb.write_char(hex_digit(c / 16))
      sb.write_char(hex_digit(c % 16))
    }
  }
  sb.to_string()
}

///|
pub fn form_encode(pairs : Array[(String, String)]) -> String {
  let parts = pairs.map(fn(p) { url_encode(p.0) + "=" + url_encode(p.1) })
  parts.join("&")
}

///|
pub fn split_lines(s : String) -> Array[String] {
  let out : Array[String] = []
  for line in s.split("\n") {
    let t = line.trim().to_string()
    if !t.is_empty() {
      out.push(t)
    }
  }
  out
}

///|
pub fn first_line(s : String) -> String? {
  let lines = split_lines(s)
  if lines.is_empty() {
    None
  } else {
    Some(lines[0])
  }
}

///|
/// "2024-05-17" -> 2024
pub fn year_of(date : String?) -> UInt? {
  match date {
    Some(d) if d.length() >= 4 =>
      try @string.parse_int(d.substring(end=4)) catch {
        _ => None
      } noraise {
        y => if y > 1800 && y < 3000 { Some(y.reinterpret_as_uint()) } else { None }
      }
    _ => None
  }
}

///|
/// Read a decimal number token starting at `start` (skipping spaces).
fn number_at(s : String, start : Int) -> (Double, Int)? {
  let mut i = start
  while i < s.length() && s.get_char(i) == Some(' ') {
    i = i + 1
  }
  let sb = StringBuilder::new()
  while i < s.length() {
    match s.get_char(i) {
      Some(c) if c.is_ascii_digit() || c == '.' => sb.write_char(c)
      Some(',') => ()
      _ => break
    }
    i = i + 1
  }
  let tok = sb.to_string()
  if tok.is_empty() {
    return None
  }
  try @string.parse_double(tok) catch {
    _ => None
  } noraise {
    n => Some((n, i))
  }
}

///|
/// Number following an emoji marker, e.g. `👤 365` -> 365.
pub fn number_after(s : String, marker : String) -> Double? {
  match s.find(marker) {
    Some(pos) =>
      match number_at(s, pos + marker.length()) {
        Some((n, _)) => Some(n)
        None => None
      }
    None => None
  }
}

///|
/// Size following a marker, e.g. `💾 18.45 GB` -> bytes.
pub fn size_after(s : String, marker : String) -> UInt64? {
  match s.find(marker) {
    Some(pos) =>
      match number_at(s, pos + marker.length()) {
        Some((n, end)) => {
          let rest = s.substring(start=end).trim().to_string().to_lower()
          let mult = if rest.has_prefix("tb") || rest.has_prefix("tib") {
            1099511627776.0
          } else if rest.has_prefix("gb") || rest.has_prefix("gib") {
            1073741824.0
          } else if rest.has_prefix("mb") || rest.has_prefix("mib") {
            1048576.0
          } else if rest.has_prefix("kb") || rest.has_prefix("kib") {
            1024.0
          } else {
            1.0
          }
          Some((n * mult).to_uint64())
        }
        None => None
      }
    None => None
  }
}

///|
/// Extract a YouTube video key from a watch / short / embed URL.
pub fn youtube_key(url : String?) -> String? {
  let u = match url {
    Some(u) => u
    None => return None
  }
  let start = match u.find("v=") {
    Some(p) => p + 2
    None =>
      match u.find("youtu.be/") {
        Some(p) => p + 9
        None =>
          match u.find("/embed/") {
            Some(p) => p + 7
            None => return None
          }
      }
  }
  let sb = StringBuilder::new()
  let mut i = start
  while i < u.length() {
    match u.get_char(i) {
      Some(c) if c.is_ascii_alphabetic() || c.is_ascii_digit() || c == '-' || c == '_' =>
        sb.write_char(c)
      _ => break
    }
    i = i + 1
  }
  let key = sb.to_string()
  if key.is_empty() {
    None
  } else {
    Some(key)
  }
}

///|
pub fn basename(p : String) -> String {
  match p.rev_find("/") {
    Some(i) => p.substring(start=i + 1)
    None => p
  }
}

///|
pub fn title_case(slug : String) -> String {
  let sb = StringBuilder::new()
  let mut up = true
  for c in slug {
    if c == '-' || c == '_' || c == ' ' {
      sb.write_char(' ')
      up = true
    } else if up {
      sb.write_string(c.to_string().to_upper())
      up = false
    } else {
      sb.write_char(c)
    }
  }
  sb.to_string()
}

///|
pub fn parse_u64(s : String) -> UInt64? {
  try @string.parse_uint64(s) catch {
    _ => None
  } noraise {
    n => Some(n)
  }
}
