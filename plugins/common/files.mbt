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
fn is_ascii_alnum(c : Char) -> Bool {
  c.is_ascii_digit() || (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z')
}

///|
/// True when a lowercase basename explicitly names a season+episode marker
/// (`s01e02`, `s3e12`, `s01.e02`, `1x02`), avoiding dimensions like `1920x1080`.
fn has_explicit_season_episode(name : String) -> Bool {
  let n = name.length()
  let mut i = 0
  while i < n {
    let prev_ok = i == 0 ||
      !(match name.get_char(i - 1) {
        Some(c) => is_ascii_alnum(c)
        None => false
      })
    if prev_ok {
      match name.get_char(i) {
        Some('s') => {
          let mut j = i + 1
          let mut sd = 0
          while j < n && sd < 2 {
            match name.get_char(j) {
              Some(c) if c.is_ascii_digit() => {
                j = j + 1
                sd = sd + 1
              }
              _ => break
            }
          }
          if sd >= 1 {
            if j < n && name.get_char(j) == Some('.') {
              j = j + 1
            }
            if j < n && name.get_char(j) == Some('e') {
              j = j + 1
              let mut ed = 0
              while j < n && ed < 3 {
                match name.get_char(j) {
                  Some(c) if c.is_ascii_digit() => {
                    j = j + 1
                    ed = ed + 1
                  }
                  _ => break
                }
              }
              if ed >= 1 {
                return true
              }
            }
          }
        }
        Some(c) if c.is_ascii_digit() => {
          let mut j = i
          let mut sd = 0
          while j < n && sd < 3 {
            match name.get_char(j) {
              Some(d) if d.is_ascii_digit() => {
                j = j + 1
                sd = sd + 1
              }
              _ => break
            }
          }
          if sd >= 1 && sd <= 2 && j < n && name.get_char(j) == Some('x') {
            j = j + 1
            let mut ed = 0
            while j < n && ed < 4 {
              match name.get_char(j) {
                Some(d) if d.is_ascii_digit() => {
                  j = j + 1
                  ed = ed + 1
                }
                _ => break
              }
            }
            if ed >= 1 && ed <= 3 {
              let next_digit = match name.get_char(j) {
                Some(d) => d.is_ascii_digit()
                None => false
              }
              if !next_digit {
                return true
              }
            }
          }
        }
        _ => ()
      }
    }
    i = i + 1
  }
  false
}

///|
/// Anime-style episode markers (`- 12`, `[12]`, `e12`, `ep12`, `episode 12`)
/// when the filename does not declare a conflicting `SxxEyy` marker.
fn matches_anime_episode(name : String, episode : UInt) -> Bool {
  if has_explicit_season_episode(name) {
    return false
  }
  let e = episode.to_string()
  let ee = pad2(episode)
  contains_token(name, " - \{ee}") ||
  contains_token(name, " - \{e}") ||
  name.contains("[\{ee}]") ||
  name.contains("(\{ee})") ||
  contains_token(name, " e\{ee}") ||
  contains_token(name, ".e\{ee}") ||
  contains_token(name, "_e\{ee}") ||
  contains_token(name, " ep\{ee}") ||
  contains_token(name, " ep.\{ee}") ||
  contains_token(name, " episode \{ee}") ||
  contains_token(name, " episode \{e}")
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
      matches_anime_episode(name, episode) || contains_token(name, "e\{ee}")
  }
}

///|
/// Pick the best playable file:
///   - episode hint:
///       1) largest video file matching strict SxxEyy (or absolute anime token when season is None)
///       2) largest video file matching anime numbering (`- 12`, `[12]`, `ep12`) with no conflicting SxxEyy
///       3) valid `file_idx` hint when its filename has no conflicting SxxEyy
///       4) single-video-file torrent when its filename has no conflicting SxxEyy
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
      if best is Some(_) {
        return best
      }
      if season is Some(_) {
        for f in pool {
          if matches_anime_episode(basename(f.path).to_lower(), ep) {
            match best {
              Some(b) if b.size >= f.size => ()
              _ => best = Some(f)
            }
          }
        }
        if best is Some(_) {
          return best
        }
      }
      match file_idx {
        Some(idx) => {
          let i = idx.reinterpret_as_int()
          for f in pool {
            if f.key == i && !has_explicit_season_episode(basename(f.path).to_lower()) {
              return Some(f)
            }
          }
        }
        None => ()
      }
      if pool.length() == 1 && !has_explicit_season_episode(basename(pool[0].path).to_lower()) {
        return Some(pool[0])
      }
      return None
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
