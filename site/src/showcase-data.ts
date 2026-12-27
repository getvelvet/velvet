// Fixtures for the getvelvet.tv homepage stage. The skipped files follow the Dune: Part Two
// candidates in crates/velvet-ranker/src/tests_v2.rs (`container_truth_solves_the_optical_remux_paradox`):
// two names say TrueHD, and only the file with a second track inside plays on an optical soundbar.

export interface WallFilm {
  id: string;
  title: string;
  year: number;
  runtime: string;
  endsAt: string;
}

export const WALL_FILMS: WallFilm[] = [
  { id: "dune-part-two", title: "Dune: Part Two", year: 2024, runtime: "2h 46m", endsAt: "11:28 PM" },
  { id: "in-the-mood-for-love", title: "In the Mood for Love", year: 2000, runtime: "1h 38m", endsAt: "10:20 PM" },
  { id: "arrival", title: "Arrival", year: 2016, runtime: "1h 56m", endsAt: "10:38 PM" },
  { id: "fantastic-mr-fox", title: "Fantastic Mr. Fox", year: 2009, runtime: "1h 27m", endsAt: "10:09 PM" },
  { id: "the-matrix", title: "The Matrix", year: 1999, runtime: "2h 16m", endsAt: "10:58 PM" },
  { id: "chernobyl", title: "Chernobyl", year: 2019, runtime: "5 episodes", endsAt: "9:42 PM" },
];

/** The places one film lives before Velvet: each shows its own spelling of the same title. */
export interface WallSource {
  id: string;
  name: string;
  entry: string;
}

export const WALL_SOURCES: WallSource[] = [
  { id: "nas", name: "NAS", entry: "Dune.Part.Two.2024.mkv" },
  { id: "jellyfin", name: "Jellyfin", entry: "Dune: Part Two (2024)" },
  { id: "plex", name: "Plex", entry: "Dune: Part Two" },
  { id: "addons", name: "Addons", entry: "Dune Part Two · 4 links" },
  { id: "webdav", name: "WebDAV", entry: "/films/dune2.mkv" },
];

export type Tone = "native" | "downmix" | "heavy" | "unverified";

/**
 * Chapter 2: the list every other app makes you choose from. Velvet checks each file against
 * the room (here a 4K TV with an optical soundbar), starts the first, and never shows the list.
 */
export interface SkippedFile {
  name: string;
  size: string;
  verdict: string;
  tone: Tone;
}

export const SKIPPED_FILES: SkippedFile[] = [
  { name: "Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX.HDR10.HEVC.TrueHD.7.1.Atmos-FGT.mkv", size: "78.4 GB", verdict: "Optical native", tone: "native" },
  { name: "Dune.Part.Two.2024.2160p.WEB-DL.DV.HDR10.HEVC.AC3.5.1.mkv", size: "24.1 GB", verdict: "Optical native", tone: "native" },
  { name: "Dune.Part.Two.2024.2160p.WEB-DL.DV.HEVC.DDP5.1.Atmos.mkv", size: "21.6 GB", verdict: "Optical downmix", tone: "downmix" },
  { name: "Dune.Part.Two.2024.1080p.BluRay.REMUX.AVC.TrueHD.7.1.mkv", size: "31.9 GB", verdict: "Heavy for optical", tone: "heavy" },
  { name: "Dune.Part.Two.2024.1080p.WEBRip.x265.10bit.AAC.2.0.mkv", size: "3.8 GB", verdict: "Audio unverified", tone: "unverified" },
  { name: "dune2_final_FIXED (1).mkv", size: "11.2 GB", verdict: "Audio unverified", tone: "unverified" },
];

export interface Chapter {
  id: "wall" | "pick" | "picture" | "handoff";
  title: string;
  /** Short label for the phone-width rail. */
  short: string;
  line: string;
}

export const CHAPTERS: Chapter[] = [
  { id: "wall", title: "One wall", short: "One wall", line: "Local folders, media servers, and addons together." },
  { id: "pick", title: "No file picking", short: "No picking", line: "Press OK. It just plays." },
  { id: "picture", title: "Clean picture", short: "Clean picture", line: "Original video, with lifted subtitles." },
  { id: "handoff", title: "On your phone", short: "On phone", line: "Couch to bed, or on the road." },
];

/** Band 2: what changes for someone arriving from each existing setup. Slugs match /for/<slug>. */
export interface SwitchFrom {
  slug: string;
  name: string;
  /** Mid-sentence name for the guide link. */
  linkName: string;
  points: { pain: string; relief: string }[];
}

export const SWITCH_FROM: SwitchFrom[] = [
  {
    slug: "plex",
    name: "Plex",
    linkName: "Plex",
    points: [
      { pain: "Server CPU spikes when a client triggers video conversion", relief: "Direct play only: picks a copy your TV decodes natively, never re-encoding video." },
      { pain: "A home screen full of things you didn’t add", relief: "Only your own library and connected sources on the wall." },
      { pain: "Plex files in one app, stream addons in another", relief: "Both sit on the same shelf." },
    ],
  },
  {
    slug: "jellyfin",
    name: "Jellyfin",
    linkName: "Jellyfin",
    points: [
      { pain: "A different TV client on every living-room box", relief: "One native client across Android TV, Fire TV, and webOS." },
      { pain: "Subtitles colliding with the playhead bar", relief: "Captions lift clear of the controls when you pause." },
      { pain: "Soft picture when the server re-encodes a file", relief: "Direct play only: plays the original video untouched (no on-the-fly conversion)." },
    ],
  },
  {
    slug: "stremio",
    name: "Stremio",
    linkName: "Stremio",
    points: [
      { pain: "Forty release names to decode from the couch", relief: "Ranks releases against your TV and soundbar, then starts the best match." },
      { pain: "Video plays, but the soundbar goes silent", relief: "Checks your audio path first and skips tracks your receiver drops." },
      { pain: "Re-entering the same addon URLs on every TV", relief: "Add them once on your home computer; every screen shares them." },
    ],
  },
  {
    slug: "kodi",
    name: "Kodi",
    linkName: "Kodi",
    points: [
      { pain: "Builds and skins breaking after an update", relief: "One install with no skins or repositories to maintain." },
      { pain: "Heavy menus crawling on a cheap stick", relief: "Catalogs and artwork run on your home computer, keeping the TV app light." },
      { pain: "Configuring every TV box by hand", relief: "TVs on your Wi-Fi find Velvet on their own." },
    ],
  },
  {
    slug: "debrid",
    name: "Debrid",
    linkName: "a debrid account",
    points: [
      { pain: "Picking a link and hoping the format works", relief: "Checks cached releases against your TV’s decoder and soundbar before starting." },
      { pain: "Debrid links in one app, local files in another", relief: "Both live on the same wall." },
      { pain: "Losing your spot when you switch rooms", relief: "Watch progress follows you across TVs and your phone browser." },
    ],
  },
  {
    slug: "local-libraries",
    name: "Own files",
    linkName: "your own files",
    points: [
      { pain: "Browsing raw folders on a TV remote", relief: "Matched posters, seasons, and phone-keyboard search." },
      { pain: "Remembering where you stopped on each TV", relief: "Resume points stay in sync across screens." },
      { pain: "Files trapped on one screen", relief: "Direct-play on any home TV, or remux to a browser with Watch Here." },
    ],
  },
];
