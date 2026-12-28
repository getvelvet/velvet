/* Samsung Tizen adapter: the `VelvetPlatform` contract over Samsung's webapis and Tizen's own API
   (strict ES5 / Chromium 69 safe). client-tv/webos/js/platform.js implements the same members. */
(function (global) {
  "use strict";

  var STORAGE_DEVICE_ID = "velvet.tizen.device_id";
  var STORAGE_AUDIO_OVERRIDE = "velvet.tizen.audio_override";

  // The remote sends arrows, OK and Back unasked. Everything else has to be claimed, and a claimed
  // key stops doing its normal job, so this is only what the shell answers to.
  var KEYS = [
    "MediaPlayPause", "MediaPlay", "MediaPause", "MediaStop", "MediaRewind", "MediaFastForward",
    "MediaTrackPrevious", "MediaTrackNext", "Info",
    "0", "1", "2", "3", "4", "5", "6", "7", "8", "9"
  ];

  // Samsung key code -> the webOS code the shell knows. Codes both share are left out.
  var KEY_MAP = {
    10009: 461, // Back
    10252: 179, // MediaPlayPause
    10232: 424, // MediaTrackPrevious
    10233: 425  // MediaTrackNext
  };
  var KEY_BACK = 10009;
  var KEY_IME_CANCEL = 65385;

  var info = {
    label: "Samsung TV",
    coreFlag: 4,
    // Registered with the Brain when the hardware probe fails outright: what every Tizen 5.5 TV
    // can play, and nothing more.
    fallbackProfile: {
      device_id: "samsung-tizen-tv",
      name: "Samsung TV",
      model: "Tizen",
      max_width: 1920,
      max_height: 1080,
      supports_hevc: true,
      supports_av1: false,
      supports_dolby_vision: false,
      supports_hdr10: false,
      audio_output: "stereo_pcm",
      max_bitrate_mbps: 40,
      device_class: "tv",
      containers: ["mkv", "mp4", "webm"]
    }
  };

  var video = null;

  function onSamsungTv() {
    return /\bTizen\b/.test((global.navigator && global.navigator.userAgent) || "");
  }

  // One of Samsung's calls, or `fallback` where this TV lacks it or refuses.
  function ask(fn, fallback) {
    try {
      var value = fn(global.webapis);
      return value === undefined || value === null ? fallback : value;
    } catch (_) {
      return fallback;
    }
  }

  function stableDeviceId(model) {
    var id = "";
    try {
      id = localStorage.getItem(STORAGE_DEVICE_ID) || "";
    } catch (_) {}
    if (!id) {
      // Random on purpose. Samsung's own device ID (DUID) stays on the TV.
      var slug = model.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
      id = "tizen-" + (slug || "tv") + "-" + Math.random().toString(36).slice(2, 8);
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
    return Promise.resolve(String(ask(function (w) { return w.network.getIp(); }, "")));
  }

  // The gateway is the home network. Whether the internet is behind it is the Brain's to say.
  function subscribeNetwork(onChange) {
    function report() {
      var lanUp = ask(function (w) { return w.network.isConnectedToGateway(); }, null);
      if (lanUp === null) return;
      onChange({
        online: lanUp,
        lanUp: lanUp,
        internetUp: null,
        ipAddress: lanUp ? String(ask(function (w) { return w.network.getIp(); }, "")) : ""
      });
    }
    report();
    return ask(function (w) { return w.network.addNetworkStateChangeListener(report); }, null);
  }

  function probeHardware() {
    var model = String(ask(function (w) { return w.productinfo.getRealModel(); }, "") ||
      ask(function (w) { return w.productinfo.getModel(); }, "") || "TV");
    var isUhd = ask(function (w) { return w.productinfo.isUdPanelSupported(); }, false) === true;
    var supportsHdr10 = ask(function (w) { return w.avinfo.isHdrTvSupport(); }, false) === true;
    var probe = document.createElement("video");
    var supportsAv1 = ask(function () {
      var mime = 'video/mp4; codecs="av01.0.12M.10"';
      return probe.canPlayType(mime) !== "" || (!!global.MediaSource && global.MediaSource.isTypeSupported(mime));
    }, false) === true;
    var override = getAudioOverride();
    // The TV does not say what its sound goes to. Stereo is the one answer that never makes the
    // Brain prefer DTS or TrueHD, which Samsung cannot play over any output.
    var resolvedAutoAudio = "stereo_pcm";

    return Promise.resolve({
      profile: {
        device_id: stableDeviceId(model),
        name: "Samsung " + model,
        model: model,
        max_width: isUhd ? 3840 : 1920,
        max_height: isUhd ? 2160 : 1080,
        supports_hevc: true,
        supports_av1: supportsAv1,
        supports_dolby_vision: false,
        supports_dv_fel: false,
        supports_hdr10: supportsHdr10,
        audio_output: override !== "auto" ? override : resolvedAutoAudio,
        max_bitrate_mbps: isUhd ? 65 : 40,
        has_hi10p_hw: false,
        supports_ordered_chapters: false,
        device_class: "tv",
        audio_decode: ["aac", "ac3", "eac3", "opus"],
        hdr_display: supportsHdr10,
        containers: ["mkv", "mp4", "webm"]
      },
      meta: {
        model: model,
        firmware: String(ask(function (w) { return w.productinfo.getFirmware(); }, "unknown")),
        resolvedAudioOutput: resolvedAutoAudio,
        audioOverride: override,
        ipAddress: String(ask(function (w) { return w.network.getIp(); }, "")),
        screen: isUhd ? "3840x2160" : "1920x1080"
      }
    });
  }

  function keepScreenOn(enabled) {
    ask(function (w) {
      var states = w.appcommon.AppCommonScreenSaverState;
      w.appcommon.setScreenSaver(enabled ? states.SCREEN_SAVER_OFF : states.SCREEN_SAVER_ON,
        function () {}, function () {});
    });
  }

  function exit() {
    if (video && video.destroy) video.destroy();
    keepScreenOn(false);
    if (global.tizen) global.tizen.application.getCurrentApplication().exit();
    else if (typeof global.close === "function") global.close();
  }

  // One by one: remotes differ, and registerKeyBatch() drops the whole list over one unknown key.
  function registerKeys() {
    if (!global.tizen || !global.tizen.tvinputdevice) return;
    KEYS.forEach(function (name) {
      try { global.tizen.tvinputdevice.registerKey(name); } catch (_) {}
    });
  }

  function mapKey(ev) {
    var field = global.document && global.document.activeElement;
    // On 2020 TVs Back closes the on-screen keyboard and reaches the page as well. It must leave
    // the field, not the app.
    if (ev.keyCode === KEY_BACK && field && field.tagName === "INPUT") return KEY_IME_CANCEL;
    return KEY_MAP[ev.keyCode] || ev.keyCode;
  }

  // AVPlay on a TV. In a desktop browser the page's own <video>, to work on the shell. A TV whose
  // Samsung API did not load gets neither: <video> there cannot play what the Brain would send.
  function createVideo(element) {
    var avplay = ask(function (w) { return w.avplay; }, null);
    if (!avplay) {
      if (onSamsungTv()) {
        throw new Error("Samsung's player (webapis.avplay) did not load. Reinstall Velvet, then restart the TV.");
      }
      return element;
    }
    var plane = document.createElement("object");
    plane.id = "av-player";
    plane.type = "application/avplayer";
    plane.className = "avplay-plane";
    plane.hidden = true;
    element.parentNode.insertBefore(plane, element);
    element.hidden = true;
    video = new global.VelvetAvplayVideo(avplay, plane, document);
    return video;
  }

  function showVideo(target, visible) {
    target.hidden = !visible;
  }

  function onVisibility(target) {
    if (target && target.visibilityChanged) target.visibilityChanged();
  }

  var exported = {
    info: info,
    probeHardware: probeHardware,
    getLocalIp: getLocalIp,
    subscribeNetwork: subscribeNetwork,
    getAudioOverride: getAudioOverride,
    setAudioOverride: setAudioOverride,
    exit: exit,
    keepScreenOn: keepScreenOn,
    mapKey: mapKey,
    createVideo: createVideo,
    showVideo: showVideo,
    onHide: onVisibility,
    onShow: onVisibility
  };

  registerKeys();
  global.VelvetPlatform = exported;
  if (typeof module !== "undefined" && module.exports) module.exports = exported;
})(typeof globalThis !== "undefined" ? globalThis : this);
