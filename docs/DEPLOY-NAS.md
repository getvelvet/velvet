# Run Velvet Brain on Docker or a NAS

Use the published `ghcr.io/getvelvet/velvet-brain:latest` image directly. You don't need Git or a local build. Pick one install method, then [finish setup](#finish-setup).

Keep host networking enabled so TVs on the same LAN can discover the brain over mDNS. Make sure TCP port `7420` is free on the host. Keep it on your trusted network and never forward it from your router.

Keep both writable directories across upgrades. `/config` holds private settings and credentials. `/data` holds the database, artwork and plugins. Keep both out of public shares. The image checks write access on startup and reports the required user and group IDs if it fails.

## Docker on Linux

Run this as the user who should own the files, in a directory you want to keep.

```bash
mkdir -p config data
docker run -d --name velvet-brain --restart unless-stopped \
  --network host --user "$(id -u):$(id -g)" \
  --mount "type=bind,src=$PWD/config,dst=/config" \
  --mount "type=bind,src=$PWD/data,dst=/data" \
  ghcr.io/getvelvet/velvet-brain:latest
```

For a local library, insert `--mount type=bind,src=/srv/media,dst=/media,readonly` before the image name. Replace `/srv/media` with your existing media directory.

## Docker Compose

For Docker Compose with a local checkout, run:

```bash
git clone --depth 1 https://github.com/getvelvet/velvet.git && cd velvet
mkdir -p config data                                                 # create these yourself so you own them
VELVET_UID=$(id -u) VELVET_GID=$(id -g) docker compose up -d         # pulls multi-arch ghcr.io image
docker compose exec velvet velvet doctor                             # what's configured, what's missing, what's next
docker compose exec velvet velvet setup-url                          # open the link to add provider keys
```

Config lives in `./config`; the database, artwork cache, and plugins live in `./data`.

## Networking and discovery

TVs discover the brain over mDNS, which requires LAN multicast (guest Wi-Fi, AP isolation, and VLAN splits block it).

- **Linux Docker (including NAS):** `docker-compose.yml` uses `network_mode: host`, so mDNS discovery works out of the box (keep host networking enabled in Synology Container Manager).
- **Docker Desktop (macOS / Windows) or bridge networking:** Multicast won't leave the VM, so prefer the native prebuilt binary from the [README](../README.md#install). If you run Docker Desktop anyway, switch to the commented `ports:` mapping in `docker-compose.yml`, set `VELVET_LAN_URL`, and point each TV at the brain once over ADB (`velvet-brain tv sideload <tv-ip> --apk ./velvet-tv.apk --brain-url http://<brain-lan-ip>:7420`).

## Unraid

1. Save the [Unraid XML template](../deploy/unraid/velvet-brain.xml) as `/boot/config/plugins/dockerMan/templates-user/my-velvet-brain.xml` on the NAS. Use the **Raw** file from GitHub.
2. Open **Docker → Add Container** and choose **velvet-brain** from the user templates.
3. Before clicking **Apply**, run these commands in the Unraid terminal to create both appdata directories and give `nobody:users` (`99:100`) ownership. If you changed the paths in the template, use those paths here too.

   ```bash
   mkdir -p /mnt/user/appdata/velvet-brain /mnt/user/appdata/velvet-brain-data
   chown 99:100 /mnt/user/appdata/velvet-brain /mnt/user/appdata/velvet-brain-data
   ```

4. In **Advanced View**, keep `--user=99:100` in **Extra Parameters**. Leave **Media** blank or select a library share and keep it read-only. Click **Apply**. Enable **Autostart** on the Docker tab if you want Velvet to start after a reboot.

## TrueNAS SCALE 24.10 (Electric Eel) or later

1. Create separate `/config` and `/data` datasets using the **Apps** preset for both. Example paths are `/mnt/tank/apps/velvet-brain/config` and `/mnt/tank/apps/velvet-brain/data`. The **SMB** preset sets `aclmode=RESTRICTED`, which can block `chmod 0600` on `admin.token` at startup. Give `apps` (`568:568`) write access to both and traversal rights on the parent directories.
2. Open **Apps → Discover Apps → ⋮ → Install via YAML**. Name the app `velvet-brain` and paste the [TrueNAS Compose YAML](../deploy/truenas/velvet-brain.yaml) into **Custom Config**.
3. Replace both `source` paths with your dataset paths. For local files, uncomment the entire `/media` volume block and replace `/mnt/tank/media` with an existing dataset that `apps` can read and traverse. Keep `read_only: true` to protect your files and `create_host_path: false` so a typo fails instead of creating a directory. Click **Save**.

If you use different IDs, change Docker's `--user` on Unraid or the Compose `user` field on TrueNAS. TrueNAS **Install via YAML** has no `.env` panel. Setting `VELVET_UID` and `VELVET_GID` under `environment:` won't change the container user.

## Finish setup

When the container is healthy, run these commands in the host terminal with Docker access.

```bash
docker exec velvet-brain velvet-brain doctor
docker exec velvet-brain velvet-brain setup-url
```

Open the full link on a device on your LAN within 15 minutes. Keep it private. The Unraid **WebUI** shortcut opens `http://<nas-ip>:7420/remote#setup` without a token. Run `setup-url` again whenever you need a fresh authorized link.

If you mounted media, add `/media` under **Local Libraries** on the setup page. Use the path inside the container. You can also [test and add the library](AGENT-SETUP.md#library-list--library-test--library-add--library-update--library-remove--library-rescan) from the terminal.

```bash
docker exec velvet-brain velvet-brain library test /media
docker exec velvet-brain velvet-brain library add /media --name Media --kind mixed
```

For series and anime folders, Velvet recognizes `S01E01` filenames, `Season 01` / `S1` / `S01` season folders (including `Show.E01` and `01` files inside them), and `Show - 01` numbering in `series` or `anime` libraries.

For the [phone remote](REMOTE-AND-PAIRING.md), open `http://<nas-ip>:7420/remote`. If it shows **Pairing needed**, run `docker exec velvet-brain velvet-brain pair-url` and open the single-use link on your phone within five minutes.

Automated checks cover both templates. [Issue #95](https://github.com/getvelvet/velvet/issues/95) tracks the remaining work to verify installs on physical Unraid and TrueNAS SCALE systems and submit the template to Unraid Community Applications.

## Memory reporting

Docker monitors such as Beszel and Portainer usually add the Linux page cache to a container's memory graph: files the kernel keeps in RAM in case they are read again. It isn't memory Velvet holds, and Linux takes it back when something else needs it. For Velvet's own use, look at `anon` in the container's cgroup stats (`total_rss` on older NAS kernels).

While it streams a local file, Velvet drops the parts you have already watched from that cache. It keeps the last 32 to 40 MiB it read for short skips back, plus the start and end of the file. Fifteen seconds after playback stops, only the start and end remain. Two cases use more: while two screens play the same file, what they have read stays cached until one of them stops or has been paused for five minutes, and ZFS keeps its own cache (ARC), which Velvet can't influence.

`ffmpeg` runs inside the container too. When it checks subtitle timing at the start of a film, its memory is counted for those few seconds.
