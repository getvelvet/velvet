/* Luna Service Bridge & webOS Hardware Profile Probe. */
(function (global) {
  "use strict";

  const STORAGE_DEVICE_ID = "velvet.webos.device_id";
  const STORAGE_AUDIO_OVERRIDE = "velvet.webos.audio_override";

  function lunaCall(uri, params, timeoutMs) {
    return new Promise((resolve) => {
      if (typeof global.PalmServiceBridge === "undefined") {
        resolve({ returnValue: false, errorText: "no PalmServiceBridge" });
        return;
      }
      let settled = false;
      const timer = setTimeout(() => {
        if (!settled) {
          settled = true;
          resolve({ returnValue: false, errorText: "luna timeout" });
        }
      }, timeoutMs || 2500);
      try {
        const bridge = new global.PalmServiceBridge();
        bridge.onservicecallback = (msg) => {
          if (settled) return;
          settled = true;
          clearTimeout(timer);
          try {
            resolve(JSON.parse(msg));
          } catch (e) {
            resolve({ returnValue: false, errorText: String(e) });
          }
        };
        bridge.call(uri, JSON.stringify(params || {}));
      } catch (e) {
        if (!settled) {
          settled = true;
          clearTimeout(timer);
          resolve({ returnValue: false, errorText: String(e) });
        }
      }
    });
  }

  function mapSoundOutput(raw) {
    const s = String(raw || "").toLowerCase();
    if (s.includes("arc") || s.includes("earc") || s.includes("hdmi")) return "hdmi_earc";
    if (s.includes("optical")) return "optical_spdif";
    return "stereo_pcm";
  }

  function stableDeviceId(model) {
    let id = "";
    try {
      id = localStorage.getItem(STORAGE_DEVICE_ID) || "";
    } catch (_) {}
    if (!id) {
      const slug = String(model || "webos").toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
      const rand = Math.random().toString(36).slice(2, 8);
      id = `webos-${slug || "tv"}-${rand}`;
      try {
        localStorage.setItem(STORAGE_DEVICE_ID, id);
      } catch (_) {}
    }
    return id;
  }

  function getAudioOverride() {
    try {
      return localStorage.getItem(STORAGE_AUDIO_OVERRIDE) || "auto";
    } catch (_) {
      return "auto";
    }
  }

  function setAudioOverride(val) {
    try {
      localStorage.setItem(STORAGE_AUDIO_OVERRIDE, val || "auto");
    } catch (_) {}
  }

  async function probeHardware() {
    let devInfo = {};
    try {
      if (global.webOSSystem && global.webOSSystem.deviceInfo) {
        devInfo = JSON.parse(global.webOSSystem.deviceInfo);
      }
    } catch (_) {}

    const [sysRes, soundRes, cfgRes] = await Promise.all([
      lunaCall("luna://com.webos.service.tv.systemproperty/getSystemInfo", {
        keys: ["modelName", "firmwareVersion", "UHD", "sdkVersion", "boardType"],
      }),
      lunaCall("luna://com.webos.service.settings/getSystemSettings", {
        category: "sound",
        keys: ["soundOutput"],
      }),
      lunaCall("luna://com.webos.service.config/getConfigs", {
        configNames: [
          "tv.model.supportHDR",
          "tv.model.supportDolbyVisionHDR",
          "tv.model.supportOpticalJack",
        ],
      }),
    ]);

    const model = sysRes.modelName || devInfo.modelName || "LG webOS TV";
    const firmware = sysRes.firmwareVersion || devInfo.platformVersion || "unknown";
    const sdkVersion = sysRes.sdkVersion || "";
    const boardType = sysRes.boardType || "";
    const isUhd = String(sysRes.UHD || "").toLowerCase() === "true" || (devInfo.screenWidth || 0) >= 3840;
    const cfgs = (cfgRes && cfgRes.configs) || {};
    const supportsHdr10 = cfgs["tv.model.supportHDR"] !== false;
    const supportsDv = cfgs["tv.model.supportDolbyVisionHDR"] === true;
    const rawSoundOutput = (soundRes && soundRes.settings && soundRes.settings.soundOutput) || "tv_speaker";

    // Probe browser-level codec capabilities dynamically
    const v = document.createElement("video");
    const can = (mime) => {
      try {
        return v.canPlayType(mime) !== "" || (global.MediaSource && MediaSource.isTypeSupported(mime));
      } catch (_) {
        return false;
      }
    };
    const supportsHevc = can('video/mp4; codecs="hvc1.2.4.L153.B0"') || can('video/mp4; codecs="hev1.1.6.L153.B0"');
    const supportsAv1 = can('video/mp4; codecs="av01.0.12M.10"') || can('video/mp4; codecs="av01.0.12M.08"');
    const audioDecode = [];
    if (can('audio/mp4; codecs="mp4a.40.2"')) audioDecode.push("aac");
    if (can('audio/mp4; codecs="ac-3"')) audioDecode.push("ac3");
    if (can('audio/mp4; codecs="ec-3"')) audioDecode.push("eac3");
    if (can('audio/mp4; codecs="opus"')) audioDecode.push("opus");
    if (can('audio/mp4; codecs="flac"')) audioDecode.push("flac");
    if (can('audio/mp4; codecs="dtsc"')) audioDecode.push("dts");

    const override = getAudioOverride();
    const audioOutput = override !== "auto" ? override : mapSoundOutput(rawSoundOutput);
    const deviceId = stableDeviceId(model);

    const profile = {
      device_id: deviceId,
      name: `LG ${model}`,
      model: model,
      max_width: isUhd ? 3840 : 1920,
      max_height: isUhd ? 2160 : 1080,
      supports_hevc: supportsHevc,
      supports_av1: supportsAv1,
      // LG Starfish only triggers Dolby Vision signaling in MP4/TS containers; DV-in-MKV
      // falls back to HDR10 on Profile 8.1/7 and breaks color on Profile 5. Keep false
      // for direct MKV ranking so the Brain selects HDR10-compatible prints cleanly.
      supports_dolby_vision: false,
      supports_dv_fel: false,
      supports_hdr10: supportsHdr10,
      audio_output: audioOutput,
      max_bitrate_mbps: isUhd ? 65 : 40,
      has_hi10p_hw: false,
      supports_ordered_chapters: false,
      device_class: "tv",
      audio_decode: audioDecode,
      hdr_display: supportsHdr10,
      containers: ["mkv", "mp4", "hls_fmp4", "webm"],
    };

    return {
      profile,
      meta: {
        model,
        firmware,
        sdkVersion,
        boardType,
        rawSoundOutput,
        audioOverride: override,
        panelType: devInfo.panelType || "unknown",
        screen: `${devInfo.screenWidth || (isUhd ? 3840 : 1920)}x${devInfo.screenHeight || (isUhd ? 2160 : 1080)}`,
      },
    };
  }

  function platformBack() {
    if (global.webOSSystem && typeof global.webOSSystem.platformBack === "function") {
      global.webOSSystem.platformBack();
    } else if (global.PalmSystem && typeof global.PalmSystem.platformBack === "function") {
      global.PalmSystem.platformBack();
    } else {
      global.close();
    }
  }

  function keepScreenOn(enabled) {
    try {
      if (global.webOSSystem && typeof global.webOSSystem.setWindowProperty === "function") {
        global.webOSSystem.setWindowProperty("keepScreenOn", enabled ? "true" : "false");
      }
    } catch (_) {}
  }

  async function getLocalIp() {
    const res = await lunaCall("luna://com.webos.service.connectionmanager/getStatus", {});
    const wired = res && res.wired && res.wired.ipAddress;
    const wifi = res && res.wifi && res.wifi.ipAddress;
    return wired || wifi || "";
  }

  global.VelvetLuna = {
    lunaCall,
    probeHardware,
    getLocalIp,
    getAudioOverride,
    setAudioOverride,
    mapSoundOutput,
    platformBack,
    keepScreenOn,
  };
})(window);
