/* SPEC-0127 FR-8: shows the state of the documents a doco converter works on, and
   polls it every 3 seconds only while one is converting and the tab is visible.
   A mark is any element with data-conv-path; its container names the project with
   data-conv-mount. This script is separate from the server side poller: it only
   reads GET /api/fs/{mount}/conversion-status. No inline script, no inline style. */
(function () {
  "use strict";

  var INTERVAL_MS = 3000;
  var timers = {};

  function label(entry) {
    if (!entry) return { text: "", cls: "", title: "" };
    if (entry.status === "converting") {
      return { text: "Converting...", cls: "badge", title: entry.service_state || "" };
    }
    if (entry.status === "done") return { text: "Converted", cls: "badge success", title: "" };
    return { text: "Conversion failed", cls: "badge danger", title: entry.error || "" };
  }

  function paint(root, byPath) {
    var marks = root.querySelectorAll("[data-conv-path]");
    for (var i = 0; i < marks.length; i++) {
      var el = marks[i];
      var l = label(byPath[el.getAttribute("data-conv-path")]);
      el.textContent = l.text;
      el.className = l.cls ? "conv-status " + l.cls : "conv-status";
      if (l.title) el.setAttribute("title", l.title);
      else el.removeAttribute("title");
      /* The reason is also readable without a hover. */
      if (l.title && l.cls.indexOf("danger") >= 0) el.textContent = l.text + ": " + l.title;
    }
  }

  function anyConverting(files) {
    for (var i = 0; i < files.length; i++) if (files[i].status === "converting") return true;
    return false;
  }

  /* One read, then a new one in 3 s while something converts and the tab shows.
     onDone(path) is called when a file that was converting is not any more. */
  function scan(root, mount, onDone) {
    var key = mount;
    var previous = (timers[key] && timers[key].converting) || {};
    if (timers[key]) {
      clearTimeout(timers[key].timer);
      delete timers[key];
    }
    function step(prev) {
      fetch("/api/fs/" + encodeURIComponent(mount) + "/conversion-status", {
        credentials: "same-origin",
        headers: { Accept: "application/json" },
      })
        .then(function (r) {
          return r.ok ? r.json() : { files: [] };
        })
        .then(function (data) {
          var files = (data && data.files) || [];
          var byPath = {};
          var now = {};
          files.forEach(function (f) {
            byPath[f.path] = f;
            if (f.status === "converting") now[f.path] = true;
          });
          paint(root, byPath);
          if (onDone) {
            Object.keys(prev).forEach(function (p) {
              if (!now[p]) onDone(p, byPath[p]);
            });
          }
          if (anyConverting(files)) schedule(now);
          else delete timers[key];
        })
        .catch(function () {
          delete timers[key];
        });
    }
    function schedule(now) {
      var entry = { converting: now };
      entry.timer = setTimeout(function () {
        if (document.visibilityState === "visible") step(now);
        else waitVisible(now);
      }, INTERVAL_MS);
      timers[key] = entry;
    }
    function waitVisible(now) {
      var handler = function () {
        if (document.visibilityState !== "visible") return;
        document.removeEventListener("visibilitychange", handler);
        step(now);
      };
      document.addEventListener("visibilitychange", handler);
      timers[key] = { converting: now };
    }
    step(previous);
  }

  window.FsaConversion = { scan: scan, label: label };

  document.addEventListener("DOMContentLoaded", function () {
    var auto = document.querySelectorAll("[data-conv-auto]");
    for (var i = 0; i < auto.length; i++) {
      scan(auto[i], auto[i].getAttribute("data-conv-mount") || "");
    }
  });
})();
