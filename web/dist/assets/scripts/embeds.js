/* Embedded YouTube, Vimeo, and Dailymotion players for Rudelguck.
 * The browser client owns synchronization, seeking, and volume; this bridge only
 * keeps a tiny state snapshot for each provider and forwards commands. */
(function () {
  "use strict";
  if (window.RudelguckEmbeds) return;

  var instances = new Map();
  var nextKey = 1;
  var scripts = new Map();
  var youtubeApi = null;

  function loadScript(url, ready) {
    if (ready && ready()) return Promise.resolve();
    if (scripts.has(url)) return scripts.get(url);
    var promise = new Promise(function (resolve, reject) {
      var script = document.createElement("script");
      script.src = url;
      script.async = true;
      script.onload = function () { resolve(); };
      script.onerror = function () {
        scripts.delete(url);
        reject(new Error("Could not load the " + hostName(url) + " player."));
      };
      document.head.appendChild(script);
    });
    scripts.set(url, promise);
    return promise;
  }

  function hostName(url) {
    if (url.indexOf("youtube") >= 0) return "YouTube";
    if (url.indexOf("vimeo") >= 0) return "Vimeo";
    if (url.indexOf("dailymotion") >= 0) return "Dailymotion";
    return "video";
  }

  function loadYouTube() {
    if (window.YT && window.YT.Player) return Promise.resolve();
    if (youtubeApi) return youtubeApi;
    youtubeApi = new Promise(function (resolve, reject) {
      var previous = window.onYouTubeIframeAPIReady;
      window.onYouTubeIframeAPIReady = function () {
        try {
          if (typeof previous === "function") previous();
        } finally {
          resolve();
        }
      };
      loadScript("https://www.youtube.com/iframe_api").catch(function (error) {
        youtubeApi = null;
        reject(error);
      });
    });
    return youtubeApi;
  }

  function errorText(error) {
    if (!error) return "The video could not be played.";
    if (typeof error === "string") return error;
    var message = error.message ? String(error.message) : "";
    if (error.name && message) return String(error.name) + ": " + message;
    if (message) return message;
    return "The video could not be played.";
  }

  function setError(instance, message) {
    if (!instance.destroyed) instance.state.error = message;
  }

  function markReady(instance) {
    if (instance.destroyed) return;
    instance.state.ready = true;
    instance.state.error = "";
    if (instance.loadTimeout) {
      clearTimeout(instance.loadTimeout);
      instance.loadTimeout = null;
    }
  }

  function finite(value) {
    var number = Number(value);
    return isFinite(number) ? number : null;
  }

  function updateTime(instance, time, duration) {
    var seconds = finite(time);
    if (seconds !== null && seconds >= 0) instance.state.time = seconds;
    var length = finite(duration);
    if (length !== null && length > 0) instance.state.duration = length;
  }

  function youtubeError(code) {
    switch (Number(code)) {
      case 2: return "The YouTube video ID is invalid.";
      case 5: return "This browser cannot play the YouTube video.";
      case 100: return "The YouTube video is unavailable.";
      case 101:
      case 150: return "The video owner does not allow embedding it.";
      default: return "YouTube could not play this video.";
    }
  }

  function sampleYouTube(instance) {
    var player = instance.api;
    if (!player || instance.destroyed) return;
    try {
      if (typeof player.getCurrentTime === "function") {
        updateTime(instance, player.getCurrentTime(), player.getDuration());
      }
      var state = player.getPlayerState();
      instance.state.buffering = state === 3;
      instance.state.ended = state === 0;
      if (state === 1) {
        instance.state.paused = false;
      } else if (state === 2 || state === 0 || state === 5 || state === -1) {
        instance.state.paused = true;
      }
    } catch (_) {}
  }

  function mountYouTube(instance, videoId) {
    return loadYouTube().then(function () {
      if (instance.destroyed) return;
      var stage = document.createElement("div");
      stage.className = "rudelguck-embed-stage";
      instance.host.replaceChildren(stage);
      return new Promise(function (resolve) {
        var settled = false;
        var ready = function () {
          if (!settled) {
            settled = true;
            resolve();
          }
        };
        instance.api = new window.YT.Player(stage, {
          videoId: videoId,
          host: "https://www.youtube-nocookie.com",
          playerVars: {
            autoplay: 0,
            controls: 0,
            disablekb: 1,
            enablejsapi: 1,
            fs: 0,
            iv_load_policy: 3,
            modestbranding: 1,
            origin: window.location.origin,
            playsinline: 1,
            rel: 0
          },
          events: {
            onReady: function () {
              markReady(instance);
              ready();
            },
            onStateChange: function (event) {
              var state = event && event.data;
              instance.state.ended = state === 0;
              instance.state.buffering = state === 3;
              if (state === 1) {
                instance.state.paused = false;
              } else if (state === 2 || state === 0 || state === 5 || state === -1) {
                instance.state.paused = true;
              }
            },
            onError: function (event) {
              setError(instance, youtubeError(event && event.data));
              ready();
            }
          }
        });
        instance.timer = setInterval(function () { sampleYouTube(instance); }, 250);
      });
    });
  }

  function mountVimeo(instance, id, accessKey) {
    return loadScript("https://player.vimeo.com/api/player.js", function () {
      return window.Vimeo && window.Vimeo.Player;
    }).then(function () {
      if (instance.destroyed) return;
      var options = {
        id: Number(id),
        autopause: false,
        byline: false,
        controls: false,
        dnt: true,
        portrait: false,
        title: false
      };
      if (accessKey) options.h = accessKey;
      instance.api = new window.Vimeo.Player(instance.host, options);
      instance.api.on("loaded", function (data) {
        markReady(instance);
        if (data) updateTime(instance, data.seconds, data.duration);
      });
      instance.api.on("play", function () {
        instance.state.paused = false;
        instance.state.ended = false;
      });
      instance.api.on("pause", function () { instance.state.paused = true; });
      instance.api.on("ended", function () {
        instance.state.ended = true;
        instance.state.paused = true;
      });
      instance.api.on("timeupdate", function (data) {
        if (data) updateTime(instance, data.seconds, data.duration);
      });
      instance.api.on("bufferstart", function () { instance.state.buffering = true; });
      instance.api.on("bufferend", function () { instance.state.buffering = false; });
      instance.api.on("error", function (error) { setError(instance, errorText(error)); });
      instance.api.ready().then(function () {
        markReady(instance);
        return instance.api.getDuration();
      }).then(function (duration) {
        updateTime(instance, null, duration);
      }).catch(function (error) {
        if (!instance.state.error) setError(instance, errorText(error));
      });
    });
  }

  function sampleDailymotion(instance) {
    var player = instance.api;
    if (!player || typeof player.getState !== "function" || instance.destroyed) return;
    Promise.resolve(player.getState()).then(function (state) {
      if (!state || instance.destroyed) return;
      updateTime(instance, state.videoTime, state.videoDuration);
      instance.state.buffering = state.playerIsBuffering === true;
      if (state.playerIsPlaying === true) {
        instance.state.paused = false;
      } else if (state.playerIsPlaying === false) {
        instance.state.paused = true;
      }
    }).catch(function () {});
  }

  function mountDailymotion(instance, videoId, playerId) {
    var url = "https://geo.dailymotion.com/libs/player/" + encodeURIComponent(playerId) + ".js";
    return loadScript(url, function () {
      return window.dailymotion && window.dailymotion.createPlayer;
    }).then(function () {
      if (instance.destroyed) return;
      var mount = document.createElement("div");
      mount.id = "rudelguck-dailymotion-" + instance.key;
      mount.className = "rudelguck-embed-mount";
      instance.host.replaceChildren(mount);
      return window.dailymotion.createPlayer(mount.id, {
        video: videoId,
        referrerPolicy: "strict-origin-when-cross-origin"
      });
    }).then(function (player) {
      if (!player || instance.destroyed) return;
      instance.api = player;
      markReady(instance);
      var events = window.dailymotion.events || {};
      var bind = function (name, handler) {
        var event = events[name];
        if (event && typeof player.on === "function") player.on(event, handler);
      };
      bind("VIDEO_PLAY", function () {
        instance.state.paused = false;
        instance.state.ended = false;
      });
      bind("VIDEO_PAUSE", function () { instance.state.paused = true; });
      bind("VIDEO_END", function () {
        instance.state.ended = true;
        instance.state.paused = true;
      });
      bind("VIDEO_TIMECHANGE", function (state) {
        if (state) updateTime(instance, state.videoTime, state.videoDuration);
      });
      bind("VIDEO_DURATIONCHANGE", function (state) {
        if (state) updateTime(instance, null, state.videoDuration);
      });
      instance.timer = setInterval(function () { sampleDailymotion(instance); }, 500);
    });
  }

  function mount(host, provider, id, accessKey, dailymotionPlayer) {
    if (!host) throw new Error("No video player container is available.");
    var key = nextKey++;
    var instance = {
      key: key,
      provider: provider,
      host: host,
      api: null,
      timer: null,
      loadTimeout: null,
      destroyed: false,
      volume: 1,
      muted: false,
      state: {
        ready: false,
        paused: true,
        ended: false,
        buffering: false,
        time: 0,
        duration: 0,
        error: ""
      }
    };
    instances.set(key, instance);
    host.replaceChildren();
    instance.loadTimeout = setTimeout(function () {
      if (!instance.state.ready && !instance.state.error) {
        setError(instance, "The video player did not load.");
      }
    }, 15000);
    var start;
    if (provider === "youtube") {
      start = mountYouTube(instance, id);
    } else if (provider === "vimeo") {
      start = mountVimeo(instance, id, accessKey);
    } else if (provider === "dailymotion") {
      start = dailymotionPlayer
        ? mountDailymotion(instance, id, dailymotionPlayer)
        : Promise.reject(new Error("Dailymotion playback is not configured on this server."));
    } else {
      start = Promise.reject(new Error("Unsupported video provider."));
    }
    start.catch(function (error) {
      setError(instance, errorText(error));
      if (instance.loadTimeout) {
        clearTimeout(instance.loadTimeout);
        instance.loadTimeout = null;
      }
    });
    return key;
  }

  function instanceFor(key) {
    var instance = instances.get(key);
    if (!instance) throw new Error("The video player is no longer open.");
    return instance;
  }

  function play(key) {
    var instance = instanceFor(key);
    try {
      if (instance.provider === "youtube" && instance.api && instance.api.playVideo) {
        instance.api.playVideo();
      } else if (instance.provider === "vimeo" && instance.api && instance.api.play) {
        var vimeoPlay = instance.api.play();
        if (vimeoPlay && vimeoPlay.catch) vimeoPlay.catch(function () {});
      } else if (instance.provider === "dailymotion" && instance.api && instance.api.play) {
        var dmPlay = instance.api.play();
        if (dmPlay && dmPlay.catch) dmPlay.catch(function () {});
      }
      return true;
    } catch (_) {
      return false;
    }
  }

  function pause(key) {
    var instance = instanceFor(key);
    try {
      if (instance.provider === "youtube" && instance.api && instance.api.pauseVideo) {
        instance.api.pauseVideo();
      } else if (instance.provider === "vimeo" && instance.api && instance.api.pause) {
        var vimeoPause = instance.api.pause();
        if (vimeoPause && vimeoPause.catch) vimeoPause.catch(function () {});
      } else if (instance.provider === "dailymotion" && instance.api && instance.api.pause) {
        var dmPause = instance.api.pause();
        if (dmPause && dmPause.catch) dmPause.catch(function () {});
      }
      return true;
    } catch (_) {
      return false;
    }
  }

  function seek(key, seconds) {
    var instance = instanceFor(key);
    var position = finite(seconds);
    if (position === null) return false;
    position = Math.max(0, position);
    try {
      if (instance.provider === "youtube" && instance.api && instance.api.seekTo) {
        instance.api.seekTo(position, true);
      } else if (instance.provider === "vimeo" && instance.api && instance.api.setCurrentTime) {
        var vimeoSeek = instance.api.setCurrentTime(position);
        if (vimeoSeek && vimeoSeek.catch) vimeoSeek.catch(function () {});
      } else if (instance.provider === "dailymotion" && instance.api && instance.api.seek) {
        var dmSeek = instance.api.seek(position);
        if (dmSeek && dmSeek.catch) dmSeek.catch(function () {});
      }
      return true;
    } catch (_) {
      return false;
    }
  }

  function applyVolume(instance) {
    if (!instance.api) return;
    try {
      if (instance.provider === "youtube") {
        instance.api.setVolume(Math.round(instance.volume * 100));
        if (instance.muted) instance.api.mute();
        else instance.api.unMute();
      } else if (instance.provider === "vimeo") {
        instance.api.setVolume(instance.volume);
        instance.api.setMuted(instance.muted);
      } else if (instance.provider === "dailymotion") {
        instance.api.setVolume(instance.muted ? 0 : instance.volume);
      }
    } catch (_) {}
  }

  function setVolume(key, level) {
    var instance = instanceFor(key);
    var value = finite(level);
    if (value === null) return false;
    instance.volume = Math.min(1, Math.max(0, value));
    applyVolume(instance);
    return true;
  }

  function setMuted(key, muted) {
    var instance = instanceFor(key);
    instance.muted = !!muted;
    applyVolume(instance);
    return true;
  }

  function clearError(key) {
    var instance = instances.get(key);
    if (instance) instance.state.error = "";
    return true;
  }

  function state(key) {
    var instance = instances.get(key);
    if (!instance) return null;
    return {
      ready: instance.state.ready,
      paused: instance.state.paused,
      ended: instance.state.ended,
      buffering: instance.state.buffering,
      time: instance.state.time,
      duration: instance.state.duration,
      error: instance.state.error
    };
  }

  function destroy(key) {
    var instance = instances.get(key);
    if (!instance) return;
    instance.destroyed = true;
    if (instance.timer) clearInterval(instance.timer);
    if (instance.loadTimeout) clearTimeout(instance.loadTimeout);
    try {
      if (instance.api && typeof instance.api.destroy === "function") instance.api.destroy();
    } catch (_) {}
    try {
      instance.host.replaceChildren();
    } catch (_) {}
    instances.delete(key);
  }

  window.RudelguckEmbeds = {
    mount: mount,
    play: play,
    pause: pause,
    seek: seek,
    setVolume: setVolume,
    setMuted: setMuted,
    clearError: clearError,
    state: state,
    destroy: destroy
  };
})();
