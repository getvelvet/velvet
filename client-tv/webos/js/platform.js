/* LG webOS adapter: the `VelvetPlatform` contract over the Luna service bridge (strict ES5 /
   Chromium 68 safe). client-tv/tizen/js/platform.js implements the same members for Samsung. */
(function (global) {
  "use strict";

  var STORAGE_DEVICE_ID = "velvet.webos.device_id";
  var STORAGE_AUDIO_OVERRIDE = "velvet.webos.audio_override";

  var info = {
    label: "LG webOS",
    coreFlag: 2,
    // Registered with the Brain when the hardware probe fails outright.
    fallbackProfile: {
      device_id: "lg-webos-tv",
      name: "LG webOS TV",
      model: "webOS",
      max_width: 3840,
      max_height: 2160,
      supports_hevc: true,
      supports_av1: true,
      supports_dolby_vision: false,
      supports_hdr10: true,
      audio_output: "stereo_pcm",
      max_bitrate_mbps: 65,
      device_class: "tv",
      containers: ["mkv", "mp4", "hls_fmp4", "webm"]
    }
  };

  function lunaCall(uri, params, timeoutMs) {
    return new Promise(function (resolve) {
      if (typeof global.PalmServiceBridge === "undefined") {
        resolve({ returnValue: false, errorText: "no PalmServiceBridge" });
        return;
      }
      var settled = false;
      var timer = setTimeout(function () {
        if (!settled) {
          settled = true;
          resolve({ returnValue: false, errorText: "luna timeout" });
        }
      }, timeoutMs || 2500);
      try {
        var bridge = new global.PalmServiceBridge();
        bridge.onservicecallback = function (msg) {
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
    var s = String(raw || "").toLowerCase();
    if (s.indexOf("arc") >= 0 || s.indexOf("earc") >= 0 || s.indexOf("hdmi") >= 0) return "hdmi_earc";
    if (s.indexOf("optical") >= 0) return "optical_spdif";
    return "stereo_pcm";
  }

  function stableDeviceId(model) {
    var id = "";
    try {
      id = localStorage.getItem(STORAGE_DEVICE_ID) || "";
    } catch (_) {}
    if (!id) {
      var slug = String(model || "webos").toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
      var rand = Math.random().toString(36).slice(2, 8);
      id = "webos-" + (slug || "tv") + "-" + rand;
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

  function getLocalIp() {
    return lunaCall("luna://com.webos.service.connectionmanager/getStatus", {}).then(function (res) {
      var wired = res && res.wired && res.wired.ipAddress;
      var wifi = res && res.wifi && res.wifi.ipAddress;
      return wired || wifi || "";
    });
  }

  function subscribeNetwork(onChange) {
    if (typeof global.PalmServiceBridge === "undefined" || typeof onChange !== "function") {
      return null;
    }
    try {
      var bridge = new global.PalmServiceBridge();
      bridge.onservicecallback = function (msg) {
        try {
          var res = JSON.parse(msg);
          var wired = res && res.wired && res.wired.state === "connected" ? (res.wired.ipAddress || "") : "";
          var wifi = res && res.wifi && res.wifi.state === "connected" ? (res.wifi.ipAddress || "") : "";
          var lanUp = !!(wired || wifi);
          var internetUp = res && typeof res.isInternetConnectionAvailable === "boolean"
            ? res.isInternetConnectionAvailable
            : null;
          var online = !!(lanUp && internetUp !== false);
          onChange({ online: online, lanUp: lanUp, internetUp: internetUp, ipAddress: wired || wifi || "" });
        } catch (_) {}
      };
      bridge.call("luna://com.webos.service.connectionmanager/getStatus", JSON.stringify({ subscribe: true }));
      return bridge;
    } catch (_) {
      return null;
    }
  }

  function probeHardware() {
    var devInfo = {};
    try {
      if (global.webOSSystem && global.webOSSystem.deviceInfo) {
        devInfo = JSON.parse(global.webOSSystem.deviceInfo);
      }
    } catch (_) {}

    return Promise.all([
      lunaCall("luna://com.webos.service.tv.systemproperty/getSystemInfo", {
        keys: ["modelName", "firmwareVersion", "UHD", "sdkVersion", "boardType"]
      }),
      lunaCall("luna://com.webos.service.settings/getSystemSettings", {
        category: "sound",
        keys: ["soundOutput"]
      }),
      lunaCall("luna://com.webos.service.config/getConfigs", {
        configNames: [
          "tv.model.supportHDR",
          "tv.model.supportDolbyVisionHDR",
          "tv.model.supportOpticalJack"
        ]
      }),
      getLocalIp().catch(function () { return ""; })
    ]).then(function (results) {
      var sysRes = results[0] || {};
      var soundRes = results[1] || {};
      var cfgRes = results[2] || {};
      var ipAddress = results[3] || "";

      var model = sysRes.modelName || devInfo.modelName || "LG webOS TV";
      var firmware = sysRes.firmwareVersion || devInfo.platformVersion || "unknown";
      var sdkVersion = sysRes.sdkVersion || "";
      var boardType = sysRes.boardType || "";
      var isUhd = String(sysRes.UHD || "").toLowerCase() === "true" || (devInfo.screenWidth || 0) >= 3840;
      var cfgs = (cfgRes && cfgRes.configs) || {};
      var supportsHdr10 = cfgs["tv.model.supportHDR"] !== false;
      var rawSoundOutput = (soundRes && soundRes.settings && soundRes.settings.soundOutput) || "tv_speaker";
      var resolvedAutoAudio = mapSoundOutput(rawSoundOutput);

      var v = document.createElement("video");
      function can(mime) {
        try {
          return v.canPlayType(mime) !== "" || (global.MediaSource && global.MediaSource.isTypeSupported(mime));
        } catch (_) {
          return false;
        }
      }
      var supportsHevc = can('video/mp4; codecs="hvc1.2.4.L153.B0"') || can('video/mp4; codecs="hev1.1.6.L153.B0"');
      var supportsAv1 = can('video/mp4; codecs="av01.0.12M.10"') || can('video/mp4; codecs="av01.0.12M.08"');
      var audioDecode = [];
      if (can('audio/mp4; codecs="mp4a.40.2"')) audioDecode.push("aac");
      if (can('audio/mp4; codecs="ac-3"')) audioDecode.push("ac3");
      if (can('audio/mp4; codecs="ec-3"')) audioDecode.push("eac3");
      if (can('audio/mp4; codecs="opus"')) audioDecode.push("opus");
      if (can('audio/mp4; codecs="flac"')) audioDecode.push("flac");
      if (can('audio/mp4; codecs="dtsc"')) audioDecode.push("dts");

      var override = getAudioOverride();
      var audioOutput = override !== "auto" ? override : resolvedAutoAudio;
      var deviceId = stableDeviceId(model);

      var profile = {
        device_id: deviceId,
        name: "LG " + model,
        model: model,
        max_width: isUhd ? 3840 : 1920,
        max_height: isUhd ? 2160 : 1080,
        supports_hevc: supportsHevc,
        supports_av1: supportsAv1,
        // LG Starfish only triggers Dolby Vision signaling in MP4/TS containers; DV-in-MKV
        // falls back to HDR10 on Profile 8.1/7 and breaks color on Profile 5.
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
        containers: ["mkv", "mp4", "hls_fmp4", "webm"]
      };

      var w = devInfo.screenWidth || (isUhd ? 3840 : 1920);
      var h = devInfo.screenHeight || (isUhd ? 2160 : 1080);

      return {
        profile: profile,
        meta: {
          model: model,
          firmware: firmware,
          sdkVersion: sdkVersion,
          boardType: boardType,
          rawSoundOutput: rawSoundOutput,
          resolvedAudioOutput: resolvedAutoAudio,
          audioOverride: override,
          ipAddress: ipAddress,
          panelType: devInfo.panelType || "unknown",
          screen: String(w) + "x" + String(h)
        }
      };
    });
  }

  // Leaves the app for the launcher.
  function exit() {
    if (global.webOSSystem && typeof global.webOSSystem.platformBack === "function") {
      global.webOSSystem.platformBack();
    } else if (global.PalmSystem && typeof global.PalmSystem.platformBack === "function") {
      global.PalmSystem.platformBack();
    } else if (typeof global.close === "function") {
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

  // The shell's key codes are webOS's own.
  function mapKey(ev) {
    return ev.keyCode;
  }

  // Starfish plays inside the page's own <video>.
  function createVideo(element) {
    return element;
  }

  function showVideo(video, visible) {
    video.hidden = !visible;
  }

  // Starfish releases and restores its own decoder around Home.
  function onHide() {}
  function onShow() {}

  var exported = {
    info: info,
    lunaCall: lunaCall,
    probeHardware: probeHardware,
    getLocalIp: getLocalIp,
    subscribeNetwork: subscribeNetwork,
    getAudioOverride: getAudioOverride,
    setAudioOverride: setAudioOverride,
    mapSoundOutput: mapSoundOutput,
    exit: exit,
    keepScreenOn: keepScreenOn,
    mapKey: mapKey,
    createVideo: createVideo,
    showVideo: showVideo,
    onHide: onHide,
    onShow: onShow
  };

  global.VelvetPlatform = exported;
  if (typeof module !== "undefined" && module.exports) module.exports = exported;
})(typeof globalThis !== "undefined" ? globalThis : this);
