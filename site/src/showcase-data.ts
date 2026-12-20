// Fixtures for the getvelvet.tv homepage stage. The source rows mirror the Dune: Part Two
// candidates in crates/velvet-ranker/src/tests_v2.rs (`container_truth_solves_the_optical_remux_paradox`):
// the same ranks hold for an optical soundbar and for HDMI eARC, only the verdicts change.

export interface WallFilm {
  id: string;
  title: string;
  year: number;
  cert: string;
  runtime: string;
  endsAt: string;
  /** How many copies of this title the wall merged into one entry. */
  copies: number;
}

export const WALL_FILMS: WallFilm[] = [
  { id: "dune-part-two", title: "Dune: Part Two", year: 2024, cert: "PG-13", runtime: "2h 46m", endsAt: "11:28 PM", copies: 5 },
  { id: "in-the-mood-for-love", title: "In the Mood for Love", year: 2000, cert: "PG", runtime: "1h 38m", endsAt: "10:20 PM", copies: 4 },
  { id: "arrival", title: "Arrival", year: 2016, cert: "PG-13", runtime: "1h 56m", endsAt: "10:38 PM", copies: 5 },
  { id: "fantastic-mr-fox", title: "Fantastic Mr. Fox", year: 2009, cert: "PG", runtime: "1h 27m", endsAt: "10:09 PM", copies: 4 },
  { id: "the-matrix", title: "The Matrix", year: 1999, cert: "R", runtime: "2h 16m", endsAt: "10:58 PM", copies: 6 },
  { id: "chernobyl", title: "Chernobyl", year: 2019, cert: "TV-MA", runtime: "5 episodes", endsAt: "9:42 PM", copies: 4 },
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

/** The top copy's release name, split so the stage can squeeze out everything but the facts. */
export const PICK_FILENAME: { text: string; keep: boolean }[] = [
  { text: "Dune.Part.Two.2024.", keep: false },
  { text: "2160p", keep: true },
  { text: ".UHD.", keep: false },
  { text: "BluRay.REMUX", keep: true },
  { text: ".", keep: false },
  { text: "HDR10", keep: true },
  { text: ".HEVC.", keep: false },
  { text: "TrueHD.7.1", keep: true },
  { text: ".Atmos-FGT.mkv", keep: false },
];

export type Room = "optical" | "earc";
export type Tone = "native" | "downmix" | "heavy" | "unverified";

export interface PickVerdict {
  label: string;
  tone: Tone;
}

/** What the filename alone suggests for the top copy, before Velvet reads the file itself. */
export const PICK_BY_NAME: Record<Room, PickVerdict> = {
  optical: { label: "Heavy for optical", tone: "heavy" },
  earc: { label: "HDMI passthrough", tone: "native" },
};

/** The top copy once Velvet has checked inside the file. */
export const PICK_CHECKED: Record<Room, PickVerdict & { found: string; why: string }> = {
  optical: {
    label: "Optical native",
    tone: "native",
    found: "DD 5.1 inside",
    why: "The name only says TrueHD. Inside the file is a track your soundbar plays as-is.",
  },
  earc: {
    label: "HDMI passthrough",
    tone: "native",
    found: "TrueHD 7.1 in full",
    why: "This room has HDMI eARC, so the full-quality track goes straight to the receiver.",
  },
};

export interface PickAlternate {
  specs: string;
  origin: string;
  verdict: Record<Room, PickVerdict>;
}

export const PICK_ALTERNATES: PickAlternate[] = [
  {
    specs: "4K · Dolby Vision · DD 5.1",
    origin: "Stream",
    verdict: { optical: { label: "Optical native", tone: "native" }, earc: { label: "HDMI passthrough", tone: "native" } },
  },
  {
    specs: "4K · Dolby Vision · DD+ Atmos",
    origin: "Stream",
    verdict: { optical: { label: "Optical downmix", tone: "downmix" }, earc: { label: "HDMI passthrough", tone: "native" } },
  },
  {
    specs: "1080p · Stereo",
    origin: "Jellyfin",
    verdict: { optical: { label: "Audio unverified", tone: "unverified" }, earc: { label: "Audio unverified", tone: "unverified" } },
  },
];

export const ROOM_SUMMARY: Record<Room, string> = {
  optical: "Living room · optical soundbar",
  earc: "Cinema room · HDMI eARC",
};

export interface Chapter {
  id: "wall" | "pick" | "picture" | "handoff";
  title: string;
  /** Short label for the phone-width rail. */
  short: string;
  line: string;
}

export const CHAPTERS: Chapter[] = [
  { id: "wall", title: "One wall", short: "One wall", line: "Your NAS, Jellyfin, Plex, and addons, merged into one shelf. No duplicates." },
  { id: "pick", title: "Picks the right copy", short: "Right copy", line: "Velvet reads the file, not the filename, and plays what this room can." },
  { id: "picture", title: "Clean picture & captions", short: "Clean picture", line: "The original file, untouched. Captions lift clear when the controls come up." },
  { id: "handoff", title: "Couch to bed", short: "Couch to bed", line: "Finish it on your phone, with Late-night audio and built-in subtitles." },
];

/** Band 2: what changes for someone arriving from each existing setup. Slugs match /for/<slug>. */
export interface SwitchFrom {
  slug: string;
  name: string;
  /** Mid-sentence name for the guide link. */
  linkName: string;
  keep: string;
  points: { pain: string; relief: string }[];
}

export const SWITCH_FROM: SwitchFrom[] = [
  {
    slug: "plex",
    name: "Plex",
    linkName: "Plex",
    keep: "Your server stays. Velvet connects to it.",
    points: [
      { pain: "A spinner while the server shrinks a 4K film", relief: "The original file plays straight on the TV, at full quality." },
      { pain: "A home screen full of things that aren’t yours", relief: "One wall with your library and your sources. Nothing else." },
      { pain: "Your films in one app, your streams in another", relief: "Plex, local folders, and streaming sources on the same shelf." },
    ],
  },
  {
    slug: "jellyfin",
    name: "Jellyfin",
    linkName: "Jellyfin",
    keep: "Your server stays. Velvet connects to it.",
    points: [
      { pain: "A different app, with different quirks, on every TV", relief: "One TV app, the same on Fire TV, Google TV, and Android TV." },
      { pain: "Subtitles that jump, flash, or sit on the controls", relief: "Calm, readable captions that lift clear when controls appear." },
      { pain: "A soft picture when the server converts the file", relief: "The original file, played as it is." },
    ],
  },
  {
    slug: "stremio",
    name: "Stremio",
    linkName: "Stremio",
    keep: "Your addon links carry over.",
    points: [
      { pain: "Setting up the same addons on every TV", relief: "Add them once at home. Every screen has them." },
      { pain: "Forty release names, and you guess which one plays", relief: "Velvet ranks them for this TV and starts the one that fits." },
      { pain: "Picture, but no sound from the soundbar", relief: "Copies your soundbar can’t play are marked before you press OK." },
    ],
  },
  {
    slug: "kodi",
    name: "Kodi",
    linkName: "Kodi",
    keep: "Your libraries carry over.",
    points: [
      { pain: "A build that breaks after an update", relief: "One install to keep current. No skins or repositories to nurse." },
      { pain: "Menus that crawl on a streaming stick", relief: "Your home computer does the heavy work. The TV app stays light." },
      { pain: "Every TV configured by hand", relief: "Screens on your Wi-Fi find Velvet on their own." },
    ],
  },
  {
    slug: "debrid",
    name: "Debrid",
    linkName: "a debrid account",
    keep: "Your account stays yours.",
    points: [
      { pain: "Picking a link and hoping it starts", relief: "Every copy is ranked for your TV and sound in under a second." },
      { pain: "Streams over here, your own files over there", relief: "Local folders and server libraries sit beside your streams." },
      { pain: "Starting over when you change rooms", relief: "Your place follows you to any TV, or to your phone." },
    ],
  },
  {
    slug: "local-libraries",
    name: "Own files",
    linkName: "your own files",
    keep: "Your files stay where they are.",
    points: [
      { pain: "A folder tree and a file manager on the TV", relief: "Posters, finish times, and a remote that makes sense." },
      { pain: "Remembering where you stopped", relief: "Velvet keeps your place on every screen." },
      { pain: "Films stuck on the screen nearest the drive", relief: "Any TV in the house, or your phone in bed." },
    ],
  },
];
