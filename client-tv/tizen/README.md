# Velvet for Samsung Tizen (`client-tv/tizen`)

Velvet for Samsung TVs from 2020 on (Tizen 5.5+): the shell and Zig core of the [LG webOS client](../webos/README.md), playing through Samsung's AVPlay.

> **Beta.** Everything here is tested against a mock that enforces Samsung's documented rules. No physical Samsung TV has run it yet; see [What a TV still has to confirm](#what-a-tv-still-has-to-confirm).

## Install

Samsung TVs only install an app signed with a certificate that lists that TV's own device ID (DUID). Nobody can sign Velvet for your TV but you, so the release package is unsigned and `scripts/sideload-tizen.sh` signs it with your certificate.

You need a Velvet Brain from the same release or newer. Older ones refuse the live connection a Samsung TV opens.

1. **Tools.** Install [Tizen Studio](https://developer.samsung.com/smarttv/develop/getting-started/using-sdk/command-line-interface.html) with the Web CLI, the TV extension and the Samsung Certificate extension.
2. **Developer Mode.** On the TV, open **Apps**, enter `12345` on the remote, turn on Developer Mode, enter your computer's IP address, and restart the TV.
3. **Certificate.** In Certificate Manager, create a **Samsung** certificate profile (not a Tizen one) for **TV** and add your TV's DUID ([Samsung's guide](https://developer.samsung.com/smarttv/develop/getting-started/setting-up-sdk/creating-certificates.html)). Keep the author certificate: updates need the same one.
4. **Install**, from a Velvet checkout:

```bash
curl -fsSLO https://github.com/getvelvet/velvet/releases/latest/download/velvet-tizen-unsigned.wgt
./scripts/sideload-tizen.sh --wgt velvet-tizen-unsigned.wgt --profile <PROFILE> --tv <TV_IP>
```

`tizen security-profiles list` shows your profiles. If the TV refuses the package, the certificate usually lacks its DUID, or Velvet is already installed under another author certificate and has to be removed first.

### Build it yourself

```bash
# Unsigned package only, no Samsung tools needed -> client-tv/tizen/dist/velvet-tizen-unsigned.wgt
./scripts/sideload-tizen.sh --build --pack-only

# Build, sign, install, and launch
./scripts/sideload-tizen.sh --build --profile <PROFILE> --tv <TV_IP>
```

The same files give the same unsigned `.wgt`, byte for byte, on any machine.

## Layout

| File | Role |
| :--- | :--- |
| `config.xml` | App ID `getvelvet0.Velvet`, Tizen 5.5, four privileges: `internet`, `tv.inputdevice`, `productinfo`, `network.public` |
| `js/platform.js` | The `VelvetPlatform` contract on Samsung's APIs: device profile, remote keys, network, screen saver, exit |
| `js/avplay-video.js` | AVPlay behind the part of `HTMLVideoElement` the shared player uses |
| `../web-shell/` | Everything else, shared with LG webOS. `scripts/stage-web-tv.py` puts the two together |

`index.html` is shared too. For Tizen, the stager adds Samsung's `webapis.js`, `avplay-video.js`, and the two Content-Security-Policy entries they need.

## How AVPlay is driven

AVPlay allows no other call while a prepare, seek or restore is pending, and it says "playing" before there is a picture. `avplay-video.js` keeps those rules in one place:

- Callers only change what is wanted. `_pump()` alone talks to AVPlay, one operation at a time, and waits for a pending one even to close it. One that has not answered after 40 seconds is given up. The next source opens only once AVPlay has really closed the last one. While it waits, `held` is true and the shell's 25-second limit for a switch, or for going back, stands still.
- `playing` fires once the clock really moves. The automatic return to the previous source depends on that.
- Before that, it checks the sound. Samsung TVs play neither DTS nor TrueHD and would go on in silence, so it switches to a track that can be heard, or reports a decode error so the next source gets its turn. A source with sound but no picture ends the same way. A film without sound, or without track details, is left alone.
- Home suspends playback. It comes back paused, with the sound track that was playing before. If the link has lapsed meanwhile, Play fetches a new one.

## Known limits

- **Audio output** stays on stereo unless you change it in Settings. The TV does not report what it is connected to, and the eARC and optical settings make the Brain prefer TrueHD and DTS, which these TVs cannot play.
- **Fill** asks AVPlay for a cropped picture. Samsung's web documentation does not list that mode, so a TV may refuse it; the picture then stays letterboxed.
- **Dolby Vision** is not supported by Samsung TVs. Such files play as HDR10 where they carry it.
- **Other apps on the TV** look the same as Velvet to the Brain, because every Tizen app sends the origin `file://`. Keep `brain.require_auth = true`, so only a paired TV gets in.

## What a TV still has to confirm

Please report these with the TV's model and Tizen version:

1. Velvet finds and connects to the Brain, and the phone remote controls it live.
2. The picture shows, with the playback controls and subtitles over it.
3. A 4K HDR10 MKV plays, resumes where you left it, and seeks forward and back.
4. Another audio language can be picked, and a film with only DTS sound moves on to another source.
5. Fill crops the picture, or leaves it letterboxed. It must not stretch it.
6. Home and back returns paused, and Play goes on from there, still filling the screen if Fill was on. Also try Home while a source is still opening, and stay away for a few minutes: the TV may freeze Velvet meanwhile, and the source must still open on return.
7. Back closes the on-screen keyboard first, and leaves Velvet only from the top of the first screen.

## Tests

```bash
./scripts/verify.sh --lane zig                         # core, LG webOS and Tizen shells
node --test client-tv/tizen/tests/*.test.mjs           # Tizen only, once the core is built
TIZEN_EXPLORER_SEEDS=20000 node --test client-tv/tizen/tests/avplay-video.test.mjs
```
