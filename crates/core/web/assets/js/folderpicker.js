/* Dialogs of the project explorer (SPEC-0132): a small modal helper, the folder picker used by
   Move and Copy, and the new folder window. Exposed as window.FsaDialogs; explorer.js calls it
   at click time, so the load order of the two scripts does not matter. */
(function () {
  "use strict";

  var MAX_NAME = 255;
  var MAX_DEPTH_CLASS = 12;

  function esc(s) {
    return String(s)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }

  function ico(name) {
    return "<svg class=\"ico\" aria-hidden=\"true\"><use href=\"#i-" + name + "\"/></svg>";
  }

  function joinPath(dir, name) {
    var cleanDir = dir === "/" ? "" : String(dir).replace(/\/+$/, "");
    return cleanDir + "/" + String(name).replace(/^\/+/, "");
  }

  function parentOf(path) {
    var cut = path.replace(/\/+$/, "").lastIndexOf("/");
    return cut <= 0 ? "/" : path.slice(0, cut);
  }

  async function api(mount, method, op, qs, payload) {
    var url = "/api/fs/" + encodeURIComponent(mount) + "/" + op + (qs ? "?" + qs : "");
    var opts = { method: method, credentials: "same-origin", headers: {} };
    if (payload !== undefined) {
      opts.headers["Content-Type"] = "application/json";
      opts.body = JSON.stringify(payload);
    }
    var resp = await fetch(url, opts);
    var data = null;
    try { data = await resp.json(); } catch (_) {}
    if (!resp.ok) {
      throw new Error((data && (data.detail || data.message || data.error)) || ("HTTP " + resp.status));
    }
    return data;
  }

  /* The generic window. opts: title, html (the body), actions [{id, label, tip, primary, danger,
     keep}], wide, onAction(id, win), onKey(event, win). A button with keep stays open after its
     click. done resolves with the id of the button used, or null for Escape and a click outside. */
  function openModal(opts) {
    var previous = document.activeElement;
    var overlay = document.createElement("div");
    overlay.className = "overlay open";
    var actions = opts.actions || [];
    var buttons = "";
    for (var i = 0; i < actions.length; i++) {
      var a = actions[i];
      buttons += "<button type=\"button\" class=\"btn" + (a.primary ? " primary" : "") + (a.danger ? " danger" : "") +
        "\" data-act=\"" + esc(a.id) + "\"" + (a.tip ? " data-tip=\"" + esc(a.tip) + "\"" : "") + ">" + esc(a.label) + "</button>";
    }
    overlay.innerHTML =
      "<div class=\"modal" + (opts.wide ? " lg" : "") + "\" role=\"dialog\" aria-modal=\"true\" aria-label=\"" + esc(opts.title) + "\">" +
      "<div class=\"modal-h\"><h3>" + esc(opts.title) + "</h3>" +
      "<button type=\"button\" class=\"btn icon sm ghost\" data-act=\"\" aria-label=\"Close\" data-tip=\"Close this window\">" + ico("x") + "</button></div>" +
      "<div class=\"modal-b col\">" + opts.html + "</div>" +
      (buttons ? "<div class=\"modal-f\">" + buttons + "</div>" : "") + "</div>";
    document.body.appendChild(overlay);

    var win = { el: overlay, body: overlay.querySelector(".modal-b"), close: null, done: null };
    win.done = new Promise(function (resolve) {
      win.close = function (value) {
        if (!overlay.parentNode) return;
        overlay.remove();
        if (previous && previous.focus) previous.focus();
        resolve(value === undefined ? null : value);
      };
    });
    win.button = function (id) { return overlay.querySelector("[data-act=\"" + id + "\"]"); };

    overlay.addEventListener("click", function (ev) {
      if (ev.target === overlay) { win.close(null); return; }
      var b = ev.target.closest ? ev.target.closest("[data-act]") : null;
      if (!b || b.disabled) return;
      var id = b.getAttribute("data-act");
      if (id === "") { win.close(null); return; }
      var keep = false;
      for (var j = 0; j < actions.length; j++) if (actions[j].id === id) keep = !!actions[j].keep;
      if (opts.onAction) opts.onAction(id, win);
      if (!keep) win.close(id);
    });
    overlay.addEventListener("keydown", function (ev) {
      if (ev.key === "Escape") { ev.preventDefault(); win.close(null); return; }
      if (opts.onKey && opts.onKey(ev, win)) return;
      if (ev.key === "Tab") trapFocus(ev, overlay);
    });
    var first = overlay.querySelector("[data-autofocus]") || overlay.querySelector(".modal-f .btn.primary") || overlay.querySelector(".modal-f .btn");
    if (first) first.focus();
    return win;
  }

  /* Tab stays inside the window, so the keyboard never reaches the page behind it. */
  function trapFocus(ev, overlay) {
    var items = overlay.querySelectorAll("button:not([disabled]), input:not([disabled]), [tabindex=\"0\"]");
    if (!items.length) return;
    var first = items[0];
    var last = items[items.length - 1];
    if (ev.shiftKey && document.activeElement === first) { ev.preventDefault(); last.focus(); }
    else if (!ev.shiftKey && document.activeElement === last) { ev.preventDefault(); first.focus(); }
  }

  function confirmBox(title, message, okLabel, danger) {
    var win = openModal({
      title: title,
      html: "<p>" + esc(message) + "</p>",
      actions: [
        { id: "cancel", label: "Cancel", tip: "Close this window and change nothing" },
        { id: "ok", label: okLabel, primary: !danger, danger: !!danger, tip: okLabel }
      ]
    });
    return win.done.then(function (id) { return id === "ok"; });
  }

  /* The name typed in the new folder window. Returns {name} (slashes at the start removed, one at
     the end too) or {error}. The server judges the same rules again; this only spares a round trip. */
  function validateFolderName(raw) {
    var name = String(raw).replace(/^\/+/, "").replace(/\/$/, "");
    if (!name.trim()) return { error: "Type a folder name." };
    var parts = name.split("/");
    for (var i = 0; i < parts.length; i++) {
      var p = parts[i];
      if (p === "") return { error: "A name has an empty part (two slashes in a row)." };
      if (p === "." || p === "..") return { error: "'" + p + "' is not a folder name." };
      if (/[\u0000-\u001f\u007f]/.test(p)) return { error: "A name has control characters." };
      if (Array.from(p).length > MAX_NAME) return { error: "A name is longer than " + MAX_NAME + " characters." };
    }
    return { name: name };
  }

  /* One name field, possibly with slashes: every level is created, an existing folder is fine.
     Resolves with the absolute path of the folder, or null when the window is closed. */
  function newFolder(opts) {
    return new Promise(function (resolve) {
      var win = openModal({
        title: "New folder",
        html:
          "<label for=\"fsa-nf-name\">Name, in " + esc(opts.parent) + "</label>" +
          "<input id=\"fsa-nf-name\" class=\"input\" type=\"text\" autocomplete=\"off\" data-autofocus placeholder=\"reports or reports/2026\">" +
          "<p class=\"muted\">A slash makes sub folders: every level is created.</p>" +
          "<div id=\"fsa-nf-error\" role=\"alert\"></div>",
        actions: [
          { id: "cancel", label: "Cancel", tip: "Close this window and create nothing" },
          { id: "create", label: "Create", primary: true, keep: true, tip: "Create this folder and every level in its name" }
        ],
        onAction: function (id) { if (id === "create") submit(); },
        onKey: function (ev) {
          if (ev.key === "Enter" && ev.target && ev.target.id === "fsa-nf-name") { ev.preventDefault(); submit(); return true; }
          return false;
        }
      });
      var input = win.el.querySelector("#fsa-nf-name");
      var errBox = win.el.querySelector("#fsa-nf-error");
      var busy = false;
      function fail(msg) { errBox.innerHTML = "<div class=\"alert err\">" + esc(msg) + "</div>"; }
      async function submit() {
        if (busy) return;
        var checked = validateFolderName(input.value);
        if (checked.error) { fail(checked.error); return; }
        busy = true;
        var path = joinPath(opts.parent, checked.name);
        try {
          await api(opts.mount, "POST", "mkdir", "", { path: path, parents: true, exist_ok: true });
          win.close("done");
          resolve(path);
        } catch (e) {
          busy = false;
          fail(e.message);
        }
      }
      win.done.then(function (id) { if (id !== "done") resolve(null); });
    });
  }

  /* The folder picker: a tree of the project's folders, the first level from `tree`, deeper levels
     read with `list` when a folder opens. opts: mount, start (preselected folder), blocked (paths
     that cannot be chosen, nor anything below them), title, label of the Select button. Resolves
     with the chosen path, or null. */
  function pickFolder(opts) {
    return new Promise(function (resolve) {
      var root = { path: "/", name: "/", loaded: false, open: true, kids: [] };
      var nodes = { "/": root };
      var blocked = opts.blocked || [];
      var selected = null;
      var focusPath = "/";
      var win = openModal({
        title: opts.title || "Choose a folder",
        wide: true,
        html:
          "<div id=\"fsa-pk-tree\" class=\"pk-tree\" role=\"tree\" aria-label=\"Folders\"></div>" +
          "<div id=\"fsa-pk-error\" role=\"alert\"></div>",
        actions: [
          { id: "new", label: "New folder", keep: true, tip: "Create a folder inside the selected one" },
          { id: "cancel", label: "Cancel", tip: "Close this window and change nothing" },
          { id: "select", label: opts.selectLabel || "Select", primary: true, tip: "Use the selected folder" }
        ],
        onAction: function (id) { if (id === "new") makeFolder(); },
        onKey: onKey
      });
      var treeEl = win.el.querySelector("#fsa-pk-tree");
      var errBox = win.el.querySelector("#fsa-pk-error");

      function isBlocked(path) {
        for (var i = 0; i < blocked.length; i++) {
          if (path === blocked[i] || path.indexOf(blocked[i] + "/") === 0) return true;
        }
        return false;
      }
      function fail(msg) { errBox.innerHTML = msg ? "<div class=\"alert err\">" + esc(msg) + "</div>" : ""; }

      function adopt(parent, entries) {
        parent.kids = [];
        for (var i = 0; i < entries.length; i++) {
          if (entries[i].kind !== "dir") continue;
          var path = joinPath(parent.path, entries[i].name);
          var node = { path: path, name: entries[i].name, loaded: false, open: false, kids: [] };
          if (entries[i].children) {
            node.loaded = true;
            adopt(node, entries[i].children);
          }
          nodes[path] = node;
          parent.kids.push(node);
        }
        parent.kids.sort(function (a, b) { return a.name < b.name ? -1 : a.name > b.name ? 1 : 0; });
        parent.loaded = true;
      }

      async function load(node) {
        if (node.loaded) return;
        if (node === root) {
          var data = await api(opts.mount, "GET", "tree", "path=%2F&max_depth=1");
          adopt(root, (data && data.tree) || []);
          return;
        }
        var listing = await api(opts.mount, "GET", "list", "path=" + encodeURIComponent(node.path));
        adopt(node, (listing && listing.entries) || []);
      }

      /* Opens every folder on the way to path, loading what is not loaded yet. */
      async function expandTo(path) {
        var acc = "";
        var parts = path.split("/").filter(Boolean);
        await load(root);
        for (var i = 0; i < parts.length; i++) {
          acc += "/" + parts[i];
          var parent = nodes[parentOf(acc)];
          if (!parent) return;
          parent.open = true;
          await load(parent);
          if (!nodes[acc]) return;
        }
        if (nodes[path]) nodes[path].open = true;
      }

      function visible(node, depth, out) {
        out.push({ node: node, depth: depth });
        if (node.open) for (var i = 0; i < node.kids.length; i++) visible(node.kids[i], depth + 1, out);
        return out;
      }

      function render() {
        var rows = visible(root, 0, []);
        var html = "";
        for (var i = 0; i < rows.length; i++) {
          var n = rows[i].node;
          var off = isBlocked(n.path);
          var hasKids = !n.loaded || n.kids.length > 0;
          html += "<div class=\"pk-item pk-d" + Math.min(rows[i].depth, MAX_DEPTH_CLASS) + (n.path === selected ? " sel" : "") +
            (off ? " off" : "") + "\" role=\"treeitem\" tabindex=\"" + (n.path === focusPath ? "0" : "-1") + "\" aria-level=\"" + (rows[i].depth + 1) +
            "\" aria-selected=\"" + (n.path === selected) + "\"" + (off ? " aria-disabled=\"true\"" : "") +
            (hasKids ? " aria-expanded=\"" + n.open + "\"" : "") + " data-path=\"" + esc(n.path) + "\">" +
            (hasKids ? "<span class=\"pk-twist\" data-twist=\"" + esc(n.path) + "\">" + ico(n.open ? "chevron-down" : "chevron-right") + "</span>" : "<span class=\"pk-twist\"></span>") +
            ico("folder") + "<span>" + esc(n.path === "/" ? "/ (root)" : n.name) + "</span></div>";
        }
        treeEl.innerHTML = html;
        var pick = win.button("select");
        if (pick) pick.disabled = !selected;
        var focused = treeEl.querySelector("[tabindex=\"0\"]");
        if (focused && treeEl.contains(document.activeElement)) focused.focus();
      }

      function select(path) {
        focusPath = path;
        if (!isBlocked(path)) selected = path;
        render();
        // Compared by value, never built into a selector: a folder name may hold any character.
        var items = treeEl.querySelectorAll("[data-path]");
        for (var i = 0; i < items.length; i++) {
          if (items[i].getAttribute("data-path") === path) { items[i].focus(); break; }
        }
      }

      async function toggle(path) {
        var node = nodes[path];
        if (!node) return;
        try {
          if (!node.open) await load(node);
          node.open = !node.open;
          fail("");
        } catch (e) { fail(e.message); }
        focusPath = path;
        render();
      }

      function onKey(ev) {
        if (!treeEl.contains(ev.target)) return false;
        var rows = visible(root, 0, []);
        var idx = -1;
        for (var i = 0; i < rows.length; i++) if (rows[i].node.path === focusPath) idx = i;
        var key = ev.key;
        if (key === "ArrowDown" && idx < rows.length - 1) select(rows[idx + 1].node.path);
        else if (key === "ArrowUp" && idx > 0) select(rows[idx - 1].node.path);
        else if (key === "Home") select(rows[0].node.path);
        else if (key === "End") select(rows[rows.length - 1].node.path);
        else if (key === "ArrowRight") {
          var cur = nodes[focusPath];
          if (cur && !cur.open) toggle(cur.path);
          else if (cur && cur.kids.length) select(cur.kids[0].path);
        } else if (key === "ArrowLeft") {
          var node = nodes[focusPath];
          if (node && node.open && node.path !== "/") toggle(node.path);
          else if (node && node.path !== "/") select(parentOf(node.path));
        } else if (key === " ") select(focusPath);
        else if (key === "Enter") {
          if (selected) win.close("select");
        } else return false;
        ev.preventDefault();
        return true;
      }

      treeEl.addEventListener("click", function (ev) {
        var twist = ev.target.closest ? ev.target.closest("[data-twist]") : null;
        if (twist) { toggle(twist.getAttribute("data-twist")); return; }
        var item = ev.target.closest ? ev.target.closest("[data-path]") : null;
        if (item) select(item.getAttribute("data-path"));
      });
      treeEl.addEventListener("dblclick", function (ev) {
        var item = ev.target.closest ? ev.target.closest("[data-path]") : null;
        if (item) toggle(item.getAttribute("data-path"));
      });

      async function makeFolder() {
        var parent = selected || "/";
        var made = await newFolder({ mount: opts.mount, parent: parent });
        if (!made) return;
        // The parent is read again so the new folder shows, then chosen.
        var node = nodes[parent];
        if (node) { node.loaded = false; node.open = true; }
        try {
          await load(node || root);
          await expandTo(made);
          fail("");
        } catch (e) { fail(e.message); }
        select(nodes[made] ? made : parent);
      }

      win.done.then(function (id) { resolve(id === "select" ? selected : null); });

      (async function start() {
        try {
          await expandTo(opts.start || "/");
        } catch (e) { fail(e.message); }
        var wanted = opts.start && nodes[opts.start] ? opts.start : "/";
        // The start folder is chosen unless it is not allowed (a folder moved into itself).
        select(wanted);
      })();
    });
  }

  window.FsaDialogs = {
    modal: openModal,
    confirm: confirmBox,
    newFolder: newFolder,
    pickFolder: pickFolder,
    validateFolderName: validateFolderName
  };
})();
