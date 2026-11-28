// Torrent file selection shared by debrid resolvers.

///|
pub(all) struct TorrentFile {
  key : Int // provider-specific identifier (RD file id, Premiumize index, ...)
  path : String
  size : UInt64
}

///|
let video_exts : Array[String] = [
  ".mkv", ".mp4", ".m4v", ".avi", ".mov", ".ts", ".m2ts", ".webm", ".wmv", ".mpg",
  ".mpeg",
]

///|
pub fn is_video(path : String) -> Bool {
  let p = path.to_lower()
  if p.contains("sample") && !p.contains("samples of") {
    return false
  }
  for ext in video_exts {
    if p.has_suffix(ext) {
      return true
    }
  }
  false
}

///|
fn pad2(n : UInt) -> String {
  if n < 10U {
    "0" + n.to_string()
  } else {
    n.to_string()
  }
}

///|
/// True when `needle` occurs in `hay` and is not followed by another digit
/// (so `e01` never matches `e010`).
fn contains_token(hay : String, needle : String) -> Bool {
  let mut from = 0
  while from < hay.length() {
    let rest = hay.substring(start=from)
    match rest.find(needle) {
      Some(p) => {
        let after = from + p + needle.length()
        match hay.get_char(after) {
          Some(c) if c.is_ascii_digit() => from = from + p + 1
          _ => return true
        }
      }
      None => return false
    }
  }
  false
}

///|
pub fn matches_episode(path : String, season : UInt?, episode : UInt) -> Bool {
  let name = basename(path).to_lower()
  let e = episode.to_string()
  let ee = pad2(episode)
  match season {
    Some(s) => {
      let ss = pad2(s)
      let sv = s.to_string()
      let candidates = [
        "s\{ss}e\{ee}",
        "s\{sv}e\{ee}",
        "s\{ss}e\{e}",
        "s\{sv}e\{e}",
        "s\{ss}.e\{ee}",
        "\{sv}x\{ee}",
      ]
      for c in candidates {
        if contains_token(name, c) {
          return true
        }
      }
      false
    }
    None =>
      // Absolute anime numbering: "e05", " - 05 ", "[05]".
      contains_token(name, "e\{ee}") ||
      contains_token(name, " - \{ee}") ||
      name.contains("[\{ee}]")
  }
}

///|
/// Pick the best playable file:
///   - episode hint: the largest video file matching SxxEyy (None if absent),
///   - otherwise a valid `file_idx` hint, else the largest video file.
pub fn select_file(
  files : Array[TorrentFile],
  file_idx : UInt?,
  season : UInt?,
  episode : UInt?,
) -> TorrentFile? {
  // Never fall back to non-video files (.exe, .rar, .iso, .nfo, etc.) — reject fake/archive torrents.
  let pool = files.filter(fn(f) { is_video(f.path) })
  if pool.is_empty() {
    return None
  }
  let mut best : TorrentFile? = None
  match episode {
    Some(ep) => {
      for f in pool {
        if matches_episode(f.path, season, ep) {
          match best {
            Some(b) if b.size >= f.size => ()
            _ => best = Some(f)
          }
        }
      }
      return best
    }
    None => ()
  }
  match file_idx {
    Some(idx) => {
      let i = idx.reinterpret_as_int()
      for f in pool {
        if f.key == i {
          return Some(f)
        }
      }
    }
    None => ()
  }
  for f in pool {
    match best {
      Some(b) if b.size >= f.size => ()
      _ => best = Some(f)
    }
  }
  best
}
