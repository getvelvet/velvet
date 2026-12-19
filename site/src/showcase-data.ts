// Canonical showcase fixtures for getvelvet.tv, grounded in crates/velvet-ranker/src/tests_v2.rs,
// docs/BRAND-LANGUAGE.md, and docs/HANDOFF.md. Every room ranking reflects real Velvet ranker rules.

export type DyeId = "oxblood" | "ochre" | "teal" | "bottle" | "rust";

export interface HeroFilm {
  id: string;
  title: string;
  year: number;
  cert: string;
  runtime: string;
  endsAt: string;
  minutes: number;
  synopsis: string;
  dye: DyeId;
  sourceCount: number;
  studio: string;
  director: string;
  composer: string;
  hueClass: string;
  /** Fits "Ends Before 11 PM" starting at 8:42 PM (138 min ceiling with 10-min margin). */
  endsBefore11: boolean;
  under95: boolean;
  miniseries?: boolean;
  episodeLabel?: string;
}

export const EVENING_FILMS: HeroFilm[] = [
  {
    id: "dune-part-two",
    title: "Dune: Part Two",
    year: 2024,
    cert: "PG-13",
    runtime: "2h 46m",
    endsAt: "11:28 PM",
    minutes: 166,
    synopsis: "Paul Atreides unites with Chani and the Fremen while seeking revenge against the conspirators who destroyed his family.",
    dye: "ochre",
    sourceCount: 5,
    studio: "Legendary",
    director: "Denis Villeneuve",
    composer: "Hans Zimmer",
    hueClass: "poster-ochre",
    endsBefore11: false,
    under95: false,
  },
  {
    id: "in-the-mood-for-love",
    title: "In the Mood for Love",
    year: 2000,
    cert: "PG",
    runtime: "1h 38m",
    endsAt: "10:20 PM",
    minutes: 98,
    synopsis: "Two neighbors form a strong bond after both suspect extramarital activities of their spouses in 1962 Hong Kong.",
    dye: "oxblood",
    sourceCount: 4,
    studio: "Jet Tone",
    director: "Wong Kar-wai",
    composer: "Shigeru Umebayashi",
    hueClass: "poster-oxblood",
    endsBefore11: true,
    under95: false,
  },
  {
    id: "arrival",
    title: "Arrival",
    year: 2016,
    cert: "PG-13",
    runtime: "1h 56m",
    endsAt: "10:38 PM",
    minutes: 116,
    synopsis: "A linguist works with the military to communicate with alien lifeforms after twelve mysterious spacecraft appear around the world.",
    dye: "teal",
    sourceCount: 5,
    studio: "21 Laps",
    director: "Denis Villeneuve",
    composer: "Jóhann Jóhannsson",
    hueClass: "poster-teal",
    endsBefore11: true,
    under95: false,
  },
  {
    id: "fantastic-mr-fox",
    title: "Fantastic Mr. Fox",
    year: 2009,
    cert: "PG",
    runtime: "1h 27m",
    endsAt: "10:09 PM",
    minutes: 87,
    synopsis: "An urbane fox cannot resist returning to his farm-raiding ways and must help his community survive the farmers’ retaliation.",
    dye: "rust",
    sourceCount: 4,
    studio: "Indian Paintbrush",
    director: "Wes Anderson",
    composer: "Alexandre Desplat",
    hueClass: "poster-rust",
    endsBefore11: true,
    under95: true,
  },
  {
    id: "the-matrix",
    title: "The Matrix",
    year: 1999,
    cert: "R",
    runtime: "2h 16m",
    endsAt: "10:58 PM",
    minutes: 136,
    synopsis: "A computer hacker learns from mysterious rebels about the true nature of his reality and his role in the war against its controllers.",
    dye: "bottle",
    sourceCount: 6,
    studio: "Warner Bros.",
    director: "Lana & Lilly Wachowski",
    composer: "Don Davis",
    hueClass: "poster-bottle",
    endsBefore11: true,
    under95: false,
  },
  {
    id: "chernobyl",
    title: "Chernobyl",
    year: 2019,
    cert: "TV-MA",
    runtime: "5 episodes",
    endsAt: "9:42 PM",
    minutes: 60,
    synopsis: "In April 1986, a huge explosion erupts at the Chernobyl nuclear power station in northern Ukraine.",
    dye: "teal",
    sourceCount: 4,
    studio: "HBO",
    director: "Johan Renck",
    composer: "Hildur Guðnadóttir",
    hueClass: "poster-slate",
    endsBefore11: true,
    under95: true,
    miniseries: true,
    episodeLabel: "5 episodes · 5h 27m total",
  },
];

export interface RankerCandidate {
  id: string;
  rawFilename: string;
  /** Tokenized raw filename parts so Beat 3 can highlight meaningful specs and dim scene clutter. */
  rawTokens: { text: string; role: "keep" | "res" | "clutter" }[];
  resolution: string;
  chips: string;
  verifiedChips: string;
  size: string;
  origin: string;
  hasVerifiedTrack: boolean;
  verifiedNote: string;
  /** Ranks (1..5) and verdict labels per room + verification mode. */
  opticalVerified: { rank: number; verdict: string; tone: "native" | "downmix" | "heavy" | "unverified"; summary: string };
  opticalFilenameOnly: { rank: number; verdict: string; tone: "native" | "downmix" | "heavy" | "unverified"; summary: string };
  earc: { rank: number; verdict: string; tone: "native" | "downmix" | "heavy" | "unverified"; summary: string };
  speakers: { rank: number; verdict: string; tone: "native" | "downmix" | "heavy" | "unverified"; summary: string };
}

/**
 * Five realistic Dune: Part Two candidates modeled directly on crates/velvet-ranker/src/tests_v2.rs
 * (`container_truth_solves_the_optical_remux_paradox` and DV P7 FEL vs P8/HDR10 demotion).
 */
export const DUNE_SOURCES: RankerCandidate[] = [
  {
    id: "remux-ac3-verified",
    rawFilename: "Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX.HDR10.HEVC.TrueHD.7.1.Atmos-FGT.mkv",
    rawTokens: [
      { text: "Dune.Part.Two.2024.", role: "clutter" },
      { text: "2160p", role: "res" },
      { text: ".UHD.", role: "clutter" },
      { text: "BluRay.REMUX", role: "keep" },
      { text: ".", role: "clutter" },
      { text: "HDR10", role: "keep" },
      { text: ".", role: "clutter" },
      { text: "HEVC", role: "keep" },
      { text: ".", role: "clutter" },
      { text: "TrueHD.7.1", role: "keep" },
      { text: ".Atmos-FGT.mkv", role: "clutter" },
    ],
    resolution: "4K",
    chips: "Remux · HDR10 · HEVC · TrueHD 7.1 · 63.7 GB",
    verifiedChips: "Checked · Remux · HDR10 · DD 5.1 + TrueHD 7.1 · 63.7 GB",
    size: "63.7 GB",
    origin: "NAS · Local library",
    hasVerifiedTrack: true,
    verifiedNote: "Container header verified: Track 2 carries a clean Dolby Digital 5.1 track for optical S/PDIF.",
    opticalVerified: {
      rank: 1,
      verdict: "Optical native",
      tone: "native",
      summary: "Filename only mentions TrueHD 7.1, but Velvet checked the file header and found a clean DD 5.1 track.",
    },
    opticalFilenameOnly: {
      rank: 4,
      verdict: "Heavy for optical",
      tone: "heavy",
      summary: "Filename only advertises TrueHD 7.1, which optical S/PDIF cannot pass without downmix.",
    },
    earc: {
      rank: 1,
      verdict: "HDMI passthrough",
      tone: "native",
      summary: "Full lossless TrueHD 7.1 Atmos + UHD Remux straight over HDMI eARC.",
    },
    speakers: {
      rank: 3,
      verdict: "Downmix to stereo",
      tone: "downmix",
      summary: "High bitrate for a bedroom stick; Velvet prefers a lighter 4K stream first.",
    },
  },
  {
    id: "webdl-dv-p8-ac3",
    rawFilename: "Dune.Part.Two.2024.2160p.MA.WEB-DL.DD5.1.DV.HDR10.H.265-FLUX.mkv",
    rawTokens: [
      { text: "Dune.Part.Two.2024.", role: "clutter" },
      { text: "2160p", role: "res" },
      { text: ".MA.", role: "clutter" },
      { text: "WEB-DL", role: "keep" },
      { text: ".", role: "clutter" },
      { text: "DD5.1", role: "keep" },
      { text: ".", role: "clutter" },
      { text: "DV.HDR10", role: "keep" },
      { text: ".", role: "clutter" },
      { text: "H.265", role: "keep" },
      { text: "-FLUX.mkv", role: "clutter" },
    ],
    resolution: "4K",
    chips: "WEB-DL · DV P8 · HEVC · AC3 5.1 · 23.1 GB",
    verifiedChips: "WEB-DL · DV P8 · HEVC · AC3 5.1 · 23.1 GB",
    size: "23.1 GB",
    origin: "Cached · Debrid",
    hasVerifiedTrack: false,
    verifiedNote: "Single-layer Dolby Vision Profile 8 with HDR10 fallback and native AC-3 5.1.",
    opticalVerified: {
      rank: 2,
      verdict: "Optical native",
      tone: "native",
      summary: "Single-layer DV P8 + native AC-3 5.1. Instant start on optical without conversion.",
    },
    opticalFilenameOnly: {
      rank: 1,
      verdict: "Optical native",
      tone: "native",
      summary: "Safest filename-only match: DV Profile 8 with HDR10 fallback and AC-3 5.1.",
    },
    earc: {
      rank: 2,
      verdict: "HDMI passthrough",
      tone: "native",
      summary: "Clean 4K DV P8 stream; ranked just behind lossless TrueHD Remux on eARC.",
    },
    speakers: {
      rank: 1,
      verdict: "Direct play",
      tone: "native",
      summary: "Lightweight 4K DV P8 + clean audio that starts immediately on TV speakers.",
    },
  },
  {
    id: "webdl-dv-eac3",
    rawFilename: "Dune.Part.Two.2024.2160p.WEB-DL.DDP5.1.Atmos.DV.H.265-CMRG.mkv",
    rawTokens: [
      { text: "Dune.Part.Two.2024.", role: "clutter" },
      { text: "2160p", role: "res" },
      { text: ".", role: "clutter" },
      { text: "WEB-DL", role: "keep" },
      { text: ".", role: "clutter" },
      { text: "DDP5.1", role: "keep" },
      { text: ".Atmos.", role: "clutter" },
      { text: "DV", role: "keep" },
      { text: ".", role: "clutter" },
      { text: "H.265", role: "keep" },
      { text: "-CMRG.mkv", role: "clutter" },
    ],
    resolution: "4K",
    chips: "WEB-DL · DV · HEVC · EAC3 5.1 · 19.7 GB",
    verifiedChips: "WEB-DL · DV · HEVC · EAC3 5.1 · 19.7 GB",
    size: "19.7 GB",
    origin: "Cached · Addon",
    hasVerifiedTrack: false,
    verifiedNote: "Dolby Digital Plus requires optical downmix on S/PDIF soundbars.",
    opticalVerified: {
      rank: 3,
      verdict: "Optical downmix",
      tone: "downmix",
      summary: "Plays cleanly, but EAC-3 must step down over optical S/PDIF.",
    },
    opticalFilenameOnly: {
      rank: 2,
      verdict: "Optical downmix",
      tone: "downmix",
      summary: "EAC-3 audio steps down over optical; ranked behind AC-3 5.1.",
    },
    earc: {
      rank: 3,
      verdict: "HDMI passthrough",
      tone: "native",
      summary: "Passes DD+ Atmos cleanly over HDMI eARC.",
    },
    speakers: {
      rank: 2,
      verdict: "Direct play",
      tone: "native",
      summary: "Low bitrate, clean HEVC decode on modest sticks.",
    },
  },
  {
    id: "remux-dv-p7-fel",
    rawFilename: "Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX.DV.P7.FEL.HEVC.TrueHD.7.1-EPSiLON.mkv",
    rawTokens: [
      { text: "Dune.Part.Two.2024.", role: "clutter" },
      { text: "2160p", role: "res" },
      { text: ".UHD.", role: "clutter" },
      { text: "BluRay.REMUX", role: "keep" },
      { text: ".", role: "clutter" },
      { text: "DV.P7.FEL", role: "keep" },
      { text: ".", role: "clutter" },
      { text: "HEVC", role: "keep" },
      { text: ".", role: "clutter" },
      { text: "TrueHD.7.1", role: "keep" },
      { text: "-EPSiLON.mkv", role: "clutter" },
    ],
    resolution: "4K",
    chips: "Remux · DV P7 FEL · HEVC · TrueHD 7.1 · 74.2 GB",
    verifiedChips: "Remux · DV P7 FEL · HEVC · TrueHD 7.1 · 74.2 GB",
    size: "74.2 GB",
    origin: "Cached · Debrid",
    hasVerifiedTrack: false,
    verifiedNote: "Android TV decoders cannot reconstruct DV Profile 7 FEL; ranked below P8/HDR10.",
    opticalVerified: {
      rank: 4,
      verdict: "Heavy for optical",
      tone: "heavy",
      summary: "DV Profile 7 FEL + unverified TrueHD 7.1—largest file, wrong choice for this TV.",
    },
    opticalFilenameOnly: {
      rank: 5,
      verdict: "Heavy for optical",
      tone: "heavy",
      summary: "DV Profile 7 FEL is demoted on Android TV and TrueHD is heavy for optical.",
    },
    earc: {
      rank: 4,
      verdict: "DV P7 demoted",
      tone: "downmix",
      summary: "Audio fits eARC, but Android TV drops the P7 FEL enhancement layer—P8/HDR10 wins.",
    },
    speakers: {
      rank: 5,
      verdict: "Avoid on stick",
      tone: "heavy",
      summary: "74 GB Profile 7 FEL remux risks black screens and stutter on modest sticks.",
    },
  },
  {
    id: "hd-unverified-aac",
    rawFilename: "Dune.Part.Two.2024.1080p.BluRay.x265.10bit.AAC2.0-QxR.mkv",
    rawTokens: [
      { text: "Dune.Part.Two.2024.", role: "clutter" },
      { text: "1080p", role: "res" },
      { text: ".BluRay.", role: "clutter" },
      { text: "x265", role: "keep" },
      { text: ".10bit.", role: "clutter" },
      { text: "AAC2.0", role: "keep" },
      { text: "-QxR.mkv", role: "clutter" },
    ],
    resolution: "1080p",
    chips: "BluRay · HEVC · AAC 2.0 · 8.3 GB",
    verifiedChips: "BluRay · HEVC · AAC 2.0 · 8.3 GB",
    size: "8.3 GB",
    origin: "Jellyfin · Bedroom",
    hasVerifiedTrack: false,
    verifiedNote: "Fallback stereo copy kept available if 4K links are slow or unavailable.",
    opticalVerified: {
      rank: 5,
      verdict: "Audio unverified",
      tone: "unverified",
      summary: "Kept as a reliable fallback if you prefer smaller bandwidth.",
    },
    opticalFilenameOnly: {
      rank: 3,
      verdict: "Audio unverified",
      tone: "unverified",
      summary: "Smaller fallback copy; audio track hasn’t been header-checked yet.",
    },
    earc: {
      rank: 5,
      verdict: "Audio unverified",
      tone: "unverified",
      summary: "1080p stereo fallback kept below 4K HDR copies.",
    },
    speakers: {
      rank: 4,
      verdict: "Stereo fallback",
      tone: "unverified",
      summary: "Clean stereo fallback for slow hotel Wi-Fi or older sticks.",
    },
  },
];

export interface SwatchEntry {
  dye: DyeId;
  name: string;
  film: string;
  year: number;
  screen: string;
  alt: string;
  note: string;
}

export const SWATCH_BOOK: SwatchEntry[] = [
  {
    dye: "oxblood",
    name: "Velvet Oxblood",
    film: "In the Mood for Love",
    year: 2000,
    screen: "remote-oxblood",
    alt: "Velvet Phone Remote in Velvet Oxblood showing In the Mood for Love above the pressed wool felt Velvet Pad.",
    note: "Lead & idle upholstery dye",
  },
  {
    dye: "ochre",
    name: "Warm Ochre",
    film: "Dune: Part Two",
    year: 2024,
    screen: "remote-ochre",
    alt: "Velvet Phone Remote in Warm Ochre showing Dune: Part Two above the pressed wool felt Velvet Pad.",
    note: "Arrakis sand & warm gold",
  },
  {
    dye: "teal",
    name: "Deep Teal",
    film: "TRON: Legacy",
    year: 2010,
    screen: "remote-teal",
    alt: "Velvet Phone Remote in Deep Teal showing TRON: Legacy above the pressed wool felt Velvet Pad.",
    note: "Cool nocturnal slate-teal",
  },
  {
    dye: "bottle",
    name: "Bottle Green",
    film: "The Matrix",
    year: 1999,
    screen: "remote-bottle",
    alt: "Velvet Phone Remote in Bottle Green showing The Matrix above the pressed wool felt Velvet Pad.",
    note: "Deep library billiard green",
  },
  {
    dye: "rust",
    name: "Terracotta Rust",
    film: "Fantastic Mr. Fox",
    year: 2009,
    screen: "remote-rust",
    alt: "Velvet Phone Remote in Terracotta Rust showing Fantastic Mr. Fox above the pressed wool felt Velvet Pad.",
    note: "Autumnal clay & burnt ochre",
  },
];
