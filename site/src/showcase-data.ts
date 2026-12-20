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
  { id: "wall", title: "One wall", short: "One wall", line: "Every library and addon on one shelf." },
  { id: "pick", title: "No file picking", short: "No picking", line: "Press OK. It just plays." },
  { id: "picture", title: "Clean picture", short: "Clean picture", line: "Full quality, with calm captions." },
  { id: "handoff", title: "Couch to bed", short: "Couch to bed", line: "Finish the film on your phone." },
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
      { pain: "A spinner while a 4K film converts", relief: "The original file plays, at full quality." },
      { pain: "A home screen that isn’t yours", relief: "One wall. Only your library." },
      { pain: "Films in one app, streams in another", relief: "Everything on the same shelf." },
    ],
  },
  {
    slug: "jellyfin",
    name: "Jellyfin",
    linkName: "Jellyfin",
    points: [
      { pain: "A different app on every TV", relief: "One app, the same on every TV." },
      { pain: "Subtitles that jump or cover the controls", relief: "Calm captions that lift clear." },
      { pain: "A soft picture when the server converts", relief: "The original file, as it is." },
    ],
  },
  {
    slug: "stremio",
    name: "Stremio",
    linkName: "Stremio",
    points: [
      { pain: "Forty release names to guess from", relief: "No list. Press OK and it plays." },
      { pain: "Picture, but no sound", relief: "Velvet starts a copy your soundbar can play." },
      { pain: "The same addons, set up on every TV", relief: "Add them once. Every screen has them." },
    ],
  },
  {
    slug: "kodi",
    name: "Kodi",
    linkName: "Kodi",
    points: [
      { pain: "A build that breaks after an update", relief: "One install. No skins or repositories to nurse." },
      { pain: "Menus that crawl on a streaming stick", relief: "The TV app stays light and quick." },
      { pain: "Every TV set up by hand", relief: "TVs on your Wi-Fi find Velvet on their own." },
    ],
  },
  {
    slug: "debrid",
    name: "Debrid",
    linkName: "a debrid account",
    points: [
      { pain: "Picking a link and hoping it starts", relief: "Press OK. The right one starts." },
      { pain: "Streams here, your own files there", relief: "Both on one wall." },
      { pain: "Starting over when you change rooms", relief: "Your place follows you." },
    ],
  },
  {
    slug: "local-libraries",
    name: "Own files",
    linkName: "your own files",
    points: [
      { pain: "A folder tree on the TV", relief: "Posters, and a remote that makes sense." },
      { pain: "Remembering where you stopped", relief: "Velvet keeps your place." },
      { pain: "Films stuck on one screen", relief: "Any TV in the house, or your phone." },
    ],
  },
];
