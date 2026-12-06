(function () {
  "use strict";

  var panel = document.getElementById("files-panel");
  if (!panel) return;

  var mount = panel.getAttribute("data-mount") || "";
  var searchEnabled = panel.getAttribute("data-search-enabled") === "true";
  var currentPath = "/";
  /* The server refuses a longer selection-info request, so the screen does not send it. */
  var MAX_INFO_PATHS = 500;

  var alertBox = document.getElementById("exp-alert");
  var breadcrumbEl = document.getElementById("exp-breadcrumb");
  var tbodyEl = document.getElementById("exp-tbody");
  var uploadInput = document.getElementById("exp-upload-input");
  var dropZone = document.getElementById("exp-drop-zone");
  var mkdirBtn = document.getElementById("exp-mkdir-btn");
  var bulkBar = document.getElementById("exp-bulk");
  var bulkCount = document.getElementById("exp-bulk-count");
  var selectAll = document.getElementById("exp-select-all");
  var zipLink = document.getElementById("exp-zip-link");
  var searchForm = document.getElementById("exp-search-form");
  var searchMode = document.getElementById("exp-search-mode");
  var searchInput = document.getElementById("exp-search-query");
  var searchResults = document.getElementById("exp-search-results");

  function apiUrl(op, qs) {
    var base = "/api/fs/" + encodeURIComponent(mount) + "/" + op;
    return qs ? base + "?" + qs : base;
  }

  function escapeHtml(s) {
    return String(s)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }

  function showAlert(msg, isError) {
    if (!alertBox) return;
    if (!msg) {
      alertBox.innerHTML = "";
      return;
    }
    var cls = isError ? "alert err" : "alert ok";
    alertBox.innerHTML = "<div class=\"" + cls + "\">" + escapeHtml(msg) + "</div>";
  }

  function joinPath(dir, name) {
    var cleanDir = dir === "/" ? "" : dir.replace(/\/+$/, "");
    var cleanName = String(name).replace(/^\/+/, "");
    return cleanDir + "/" + cleanName;
  }

  function fmtSize(bytes) {
    if (bytes === null || bytes === undefined) return "";
    if (bytes >= 1073741824) return (bytes / 1073741824).toFixed(2) + " GiB";
    if (bytes >= 1048576) return (bytes / 1048576).toFixed(2) + " MiB";
    if (bytes >= 1024) return (bytes / 1024).toFixed(1) + " KiB";
    return bytes + " B";
  }

  function extOf(path) {
    var base = path.split("/").pop() || "";
    var idx = base.lastIndexOf(".");
    return idx >= 0 ? base.slice(idx + 1).toLowerCase() : "";
  }

  function renderMarkdownSafe(raw) {
    var escaped = escapeHtml(raw);
    var lines = escaped.split(/\r?\n/);
    var out = [];
    var inCode = false;
    for (var i = 0; i < lines.length; i++) {
      var line = lines[i];
      if (line.indexOf("```") === 0) {
        if (!inCode) {
          out.push("<pre><code>");
          inCode = true;
        } else {
          out.push("</code></pre>");
          inCode = false;
        }
        continue;
      }
      if (inCode) {
        out.push(line + "\n");
        continue;
      }
      if (line.indexOf("### ") === 0) {
        out.push("<h4>" + line.slice(4) + "</h4>");
      } else if (line.indexOf("## ") === 0) {
        out.push("<h3>" + line.slice(3) + "</h3>");
      } else if (line.indexOf("# ") === 0) {
        out.push("<h2>" + line.slice(2) + "</h2>");
      } else if (line.indexOf("- ") === 0 || line.indexOf("* ") === 0) {
        out.push("<li>" + line.slice(2) + "</li>");
      } else if (line.trim() === "") {
        out.push("<br>");
      } else {
        var inline = line
          .replace(/`([^`]+)`/g, "<code>$1</code>")
          .replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>");
        out.push("<p>" + inline + "</p>");
      }
    }
    if (inCode) out.push("</code></pre>");
    return out.join("");
  }

  async function apiJson(method, op, qs, payload) {
    var opts = { method: method, credentials: "same-origin", headers: {} };
    if (payload !== undefined) {
      opts.headers["Content-Type"] = "application/json";
      opts.body = JSON.stringify(payload);
    }
    var resp = await fetch(apiUrl(op, qs), opts);
    var data = null;
    try {
      data = await resp.json();
    } catch (_) {}
    if (!resp.ok) {
      var detail = (data && (data.detail || data.message || data.error)) || ("HTTP " + resp.status);
      throw new Error(detail);
    }
    return data;
  }

  function renderBreadcrumb() {
    if (!breadcrumbEl) return;
    var parts = currentPath.split("/").filter(Boolean);
    var html = "<button type=\"button\" class=\"btn sm\" data-nav=\"/\" data-tip=\"Go to the root folder\">/</button>";
    var acc = "";
    for (var i = 0; i < parts.length; i++) {
      acc += "/" + parts[i];
      html += " <span class=\"muted\">/</span> <button type=\"button\" class=\"btn sm\" data-tip=\"Go to this folder\" data-nav=\"" +
        escapeHtml(acc) + "\">" + escapeHtml(parts[i]) + "</button>";
    }
    breadcrumbEl.innerHTML = html;
    if (zipLink) {
      zipLink.href = apiUrl("download-zip", "path=" + encodeURIComponent(currentPath));
    }
  }

  /* keep: a reload of the same folder (a finished conversion) leaves the ticked rows ticked. */
  async function loadDir(path, keep) {
    currentPath = path || "/";
    if (!keep) selected = {};
    renderBreadcrumb();
    showAlert("", false);
    try {
      var data = await apiJson("GET", "list", "path=" + encodeURIComponent(currentPath));
      renderEntries((data && data.entries) || []);
    } catch (e) {
      showAlert(e.message, true);
    }
  }

  /* Icon only buttons carry data-tip: tips.js shows the one white bubble after a second of hover. */
  function ico(name) {
    return "<svg class=\"ico\" aria-hidden=\"true\"><use href=\"#i-" + name + "\"/></svg>";
  }
  function iconLink(href, icon, label) {
    return "<a class=\"btn icon sm ghost\" href=\"" + escapeHtml(href) + "\" data-tip=\"" + escapeHtml(label) +
      "\" aria-label=\"" + escapeHtml(label) + "\">" + ico(icon) + "</a>";
  }
  function iconBtn(attr, value, icon, label, extra) {
    return "<button type=\"button\" class=\"btn icon sm" + (extra ? "" : " ghost") + (extra || "") + "\" " + attr + "=\"" + escapeHtml(value) +
      "\" data-tip=\"" + escapeHtml(label) + "\" aria-label=\"" + escapeHtml(label) + "\">" + ico(icon) + "</button>";
  }

  /* The row actions, one list for two renderers: the icons of a desktop row (rowIcons) and the
     entries of the phone sheet (openSheet). Each carries the data attribute the panel click
     handler below already serves, so a tap on a sheet entry runs the very same code as a click on
     the icon. "when" says which items the action applies to. */
  var ROW_ACTIONS = [
    { attr: "data-preview", icon: "eye", label: "Preview", tip: "Show a preview of this file", when: "file" },
    { attr: "data-meta", icon: "file-text", label: "File metadata", tip: "Open the metadata of this file: text, images, tables, chunks", when: "file" },
    { attr: "data-recalc-index", icon: "database", label: "Recalculate search entries", tip: "Rebuild the search entries of this file now", when: "file" },
    { attr: "data-recalc-conv", icon: "refresh", label: "Convert again", tip: "Convert this document to Markdown again", when: "convertible" },
    { attr: "data-rename", icon: "edit", label: "Rename", tip: "Rename this item", when: "any" },
    { attr: "data-move", icon: "arrow-right", label: "Move", tip: "Move this item to another folder", when: "any" },
    { attr: "data-copy", icon: "copy", label: "Copy", tip: "Copy this item to another place", when: "any" },
    { attr: "data-delete", icon: "trash", label: "Delete", tip: "Delete this item, it goes to the trash", when: "any", danger: true }
  ];

  /* What can be done to one item: the download link first, then the actions that apply to it. */
  function rowActions(path, isDir, name) {
    var encFull = encodeURIComponent(path);
    var list = [{
      href: isDir ? apiUrl("download-zip", "path=" + encFull) : apiUrl("download", "path=" + encFull),
      icon: "download", label: "Download", tip: "Download this file"
    }];
    for (var i = 0; i < ROW_ACTIONS.length; i++) {
      var a = ROW_ACTIONS[i];
      if (a.when === "file" && isDir) continue;
      if (a.when === "convertible" && (isDir || !isConvertible(name))) continue;
      list.push({ attr: a.attr, value: path, icon: a.icon, label: a.label, tip: a.tip, danger: a.danger === true, dir: isDir });
    }
    return list;
  }

  function rowIcons(path, isDir, name) {
    var list = rowActions(path, isDir, name);
    var html = "<div class=\"row row-actions\">";
    for (var i = 0; i < list.length; i++) {
      var a = list[i];
      if (a.href) html += iconLink(a.href, a.icon, a.tip);
      else html += iconBtn(a.attr, a.value, a.icon, a.tip, a.danger ? " danger\" data-dir=\"" + (a.dir ? "1" : "0") : "");
    }
    return html + "</div>";
  }

  /* The phone sheet: the same actions as text entries. A tap closes it and the click goes on to
     the panel handler through the entry's own data attribute. */
  var sheetEl = null;
  function closeSheet() {
    if (sheetEl) { sheetEl.remove(); sheetEl = null; }
  }
  function openSheet(path) {
    closeSheet();
    var isDir = shown[path] === true;
    var list = rowActions(path, isDir, baseName(path));
    var html = "<div class=\"sheet-backdrop\" data-sheet-close></div><div class=\"sheet\" role=\"dialog\" aria-modal=\"true\" aria-label=\"Actions\">" +
      "<div class=\"sheet-h\">" + escapeHtml(baseName(path)) + "</div>";
    for (var i = 0; i < list.length; i++) {
      var a = list[i];
      if (a.href) {
        html += "<a class=\"sheet-item\" href=\"" + escapeHtml(a.href) + "\" data-sheet-close>" + ico(a.icon) + "<span>" + escapeHtml(a.label) + "</span></a>";
      } else {
        html += "<button type=\"button\" class=\"sheet-item" + (a.danger ? " danger" : "") + "\" " + a.attr + "=\"" + escapeHtml(a.value) + "\"" +
          (a.danger ? " data-dir=\"" + (a.dir ? "1" : "0") + "\"" : "") + " data-sheet-close>" + ico(a.icon) + "<span>" + escapeHtml(a.label) + "</span></button>";
      }
    }
    sheetEl = document.createElement("div");
    sheetEl.innerHTML = html + "</div>";
    // Inside the panel, so the panel click handler serves the entries.
    panel.appendChild(sheetEl);
    var first = sheetEl.querySelector(".sheet-item");
    if (first) first.focus();
  }

  document.addEventListener("keydown", function (ev) {
    if (ev.key === "Escape") closeSheet();
  });

  var fileSizes = {};
  /* The rows on screen (path to "is a folder") and the ones ticked. Both are reset with the folder. */
  var shown = {};
  var selected = {};
  /* The documents a converter is offered (the server's built in list; it refuses the rest). */
  var CONVERTIBLE = /\.(pptx|pptm|potx|ppsx|ppt|docx|doc|pdf|mp3|m4a|wav|ogg|flac|aac|opus|wma|mp4|mov|mkv|webm|avi|m4v|mpeg|mpg)$/i;
  function isConvertible(name) { return CONVERTIBLE.test(name); }
  function renderEntries(entries) {
    if (!tbodyEl) return;
    shown = {};
    if (!entries.length) {
      tbodyEl.innerHTML = "<tr><td colspan=\"5\" class=\"muted\">Empty folder.</td></tr>";
      refreshBulk();
      return;
    }
    var rows = "";
    for (var i = 0; i < entries.length; i++) {
      var e = entries[i];
      var full = joinPath(currentPath, e.name);
      var encFull = encodeURIComponent(full);
      var encMount = encodeURIComponent(mount);
      var isDir = e.kind === "dir";
      var label = isDir ? (escapeHtml(e.name) + "/") : escapeHtml(e.name);
      // A folder is entered by its name; a file is only named, its actions are the icons.
      fileSizes[full] = e.size || 0;
      shown[full] = isDir;
      var openBtn = isDir
        ? "<button type=\"button\" class=\"btn sm\" data-tip=\"Open this folder\" data-nav=\"" + escapeHtml(full) + "\">" + label + "</button>"
        : "<strong class=\"file-name\">" + label + "</strong>";
      rows += "<tr data-row=\"" + escapeHtml(full) + "\">" +
        "<td class=\"sel-col\"><input type=\"checkbox\" data-select=\"" + escapeHtml(full) + "\" data-dir=\"" + (isDir ? "1" : "0") + "\"" + (selected[full] !== undefined ? " checked" : "") +
        " aria-label=\"Select " + escapeHtml(e.name) + "\" data-tip=\"Select this item for a bulk action\"></td>" +
        "<td class=\"name-cell\">" + openBtn + (isDir ? "" : " <span data-conv-path=\"" + escapeHtml(full) + "\"></span>") + "</td>" +
        "<td>" + (isDir ? "Folder" : escapeHtml(fmtSize(e.size))) + "</td>" +
        "<td class=\"mtime-col\">" + escapeHtml(e.mtime ? new Date(e.mtime * 1000).toISOString().slice(0, 19).replace("T", " ") : "") + "</td>" +
        "<td class=\"actions\">" + rowIcons(full, isDir, e.name) +
          "<button type=\"button\" class=\"btn icon sm ghost row-more\" data-more=\"" + escapeHtml(full) + "\" data-tip=\"More actions for this item\" aria-label=\"More actions\" aria-haspopup=\"dialog\">" + ico("more-h") + "</button>" +
        "</td></tr>";
    }
    tbodyEl.innerHTML = rows;
    refreshBulk();
    watchConversions();
  }

  /* The state of the documents a doco converter works on (conversion.js). A finished
     conversion changes what its Preview shows, so the folder is read again. */
  function watchConversions() {
    if (!window.FsaConversion || !tbodyEl) return;
    window.FsaConversion.scan(tbodyEl, mount, function () {
      loadDir(currentPath, true);
    });
  }

  /* The file modal: the preview or the metadata of one file, chosen by its row icon. */
  var fileModal = null;
  var fileBody = null;
  var fileTitle = null;
  var fileActions = null;
  function ensureModal() {
    if (fileModal) return;
    fileModal = document.createElement("div");
    fileModal.className = "overlay";
    fileModal.id = "exp-modal";
    fileModal.innerHTML =
      "<div class=\"modal lg\"><div class=\"modal-h\"><h3 id=\"exp-modal-title\"></h3>" +
      "<button type=\"button\" class=\"btn icon sm ghost\" data-close aria-label=\"Close\" data-tip=\"Close this window\">" + ico("x") + "</button></div>" +
      "<div class=\"modal-b col\"><div class=\"row\" id=\"exp-modal-actions\"></div><div id=\"exp-modal-body\"></div></div></div>";
    document.body.appendChild(fileModal);
    fileBody = document.getElementById("exp-modal-body");
    fileTitle = document.getElementById("exp-modal-title");
    fileActions = document.getElementById("exp-modal-actions");
  }

  function openFile(path, size, view) {
    ensureModal();
    var encPath = encodeURIComponent(path);
    fileTitle.textContent = path;
    fileActions.innerHTML = "";
    fileModal.classList.add("open");
    if (view === "meta") showMetadata(path);
    else if (isConvertible(path)) showConvertedOrPreview(path, size);
    else showPreview(path, size);
  }

  async function showMetadata(path) {
    var url = "/app/file-metadata?mount_id=" + encodeURIComponent(mount) + "&path=" + encodeURIComponent(path);
    fileBody.innerHTML = "<p class=\"muted\">Loading...</p>";
    try {
      var resp = await fetch(url, { credentials: "same-origin", headers: { Accept: "text/html" } });
      if (!resp.ok) throw new Error("HTTP " + resp.status);
      var doc = new DOMParser().parseFromString(await resp.text(), "text/html");
      var src = doc.querySelector("main.content");
      if (!src) throw new Error("no content");
      var head = src.querySelector(".page-head");
      if (head) head.remove();
      fileBody.innerHTML = src.innerHTML;
      if (window.FsaConversion) window.FsaConversion.scan(fileBody, mount);
    } catch (e) {
      fileBody.innerHTML = "<p class=\"muted\">File metadata unavailable: " + escapeHtml(e.message) + "</p>";
    }
  }

  /* A converted document previews its metadata text (the stored conversion, no file is
     written next to it); a document never converted gets the usual preview. */
  async function showConvertedOrPreview(path, size) {
    try {
      var data = await apiJson("GET", "document-view", "path=" + encodeURIComponent(path) + "&view=text");
      if (data && typeof data.text === "string") {
        fileBody.innerHTML = "<div class=\"md-preview\">" + renderMarkdownSafe(data.text) + "</div>";
        return;
      }
    } catch (e) { /* never converted: fall through to the usual preview */ }
    showPreview(path, size);
  }

  async function showPreview(path, size) {
    var ext = extOf(path);
    var encPath = encodeURIComponent(path);
    var pvHref = apiUrl("preview", "path=" + encPath);
    var raster = ["png", "jpg", "jpeg", "gif", "webp", "bmp"];
    var textExts = ["txt", "md", "markdown", "json", "yaml", "yml", "toml", "rs", "py", "js", "ts", "css", "csv", "log", "sh", "sql", "xml", "html", "svg", "ini", "cfg"];
    if (raster.indexOf(ext) >= 0) {
      fileBody.innerHTML = "<div><img src=\"" + escapeHtml(pvHref) + "\" alt=\"" + escapeHtml(path) + "\"></div>";
      return;
    }
    if (ext === "pdf") {
      fileBody.innerHTML = "<iframe sandbox src=\"" + escapeHtml(pvHref) + "\" title=\"" + escapeHtml(path) + "\"></iframe>";
      return;
    }
    if (textExts.indexOf(ext) >= 0 && (!size || size <= 524288)) {
      try {
        var data = await apiJson("GET", "read", "path=" + encPath);
        var content = (data && data.content) || "";
        if (ext === "md" || ext === "markdown") {
          fileBody.innerHTML = "<div class=\"md-preview\">" + renderMarkdownSafe(content) + "</div>";
        } else {
          fileBody.innerHTML = "";
          var pre = document.createElement("pre");
          pre.textContent = content;
          fileBody.appendChild(pre);
        }
      } catch (e) {
        fileBody.innerHTML = "<p class=\"muted\">Preview unavailable: " + escapeHtml(e.message) + "</p>";
      }
      return;
    }
    fileBody.innerHTML = "<p class=\"muted\">Binary or large file: use Download to open it.</p>";
  }

  async function uploadFiles(fileList) {
    if (!fileList || !fileList.length) return;
    var fd = new FormData();
    fd.append("directory", currentPath);
    for (var i = 0; i < fileList.length; i++) {
      fd.append("files", fileList[i], fileList[i].name);
    }
    try {
      var resp = await fetch(apiUrl("upload"), { method: "POST", credentials: "same-origin", body: fd });
      var data = null;
      try { data = await resp.json(); } catch (_) {}
      if (!resp.ok) {
        var detail = (data && (data.detail || data.message || data.error)) || ("Upload failed (" + resp.status + ")");
        showAlert(detail, true);
        return;
      }
      showAlert("Uploaded " + fileList.length + " file(s).", false);
      await loadDir(currentPath);
    } catch (e) {
      showAlert(e.message, true);
    }
  }


  /* ---- Selection and bulk actions (SPEC-0132) ---- */

  function selectedPaths() { return Object.keys(selected); }

  /* Keeps the page in step with `selected`: the boxes, the header box, the bar above the table. */
  function refreshBulk() {
    var paths = Object.keys(selected);
    for (var i = 0; i < paths.length; i++) if (shown[paths[i]] === undefined) delete selected[paths[i]];
    var boxes = tbodyEl ? tbodyEl.querySelectorAll("input[data-select]") : [];
    var ticked = 0;
    for (var j = 0; j < boxes.length; j++) {
      var on = selected[boxes[j].getAttribute("data-select")] !== undefined;
      boxes[j].checked = on;
      if (on) ticked++;
    }
    if (selectAll) {
      selectAll.checked = boxes.length > 0 && ticked === boxes.length;
      selectAll.indeterminate = ticked > 0 && ticked < boxes.length;
    }
    var n = Object.keys(selected).length;
    if (bulkBar) bulkBar.hidden = n === 0;
    if (bulkCount) bulkCount.textContent = n + " selected";
  }

  function setSelected(path, on) {
    if (on) selected[path] = shown[path] === true;
    else delete selected[path];
  }

  /* One action over many items. work(path, isDir) resolves "ok" or "skip" and throws to fail;
     one failure never stops the others. The alert reads "12 requested, 2 skipped, 1 failed: reason". */
  async function runBulk(label, paths, work) {
    var skipped = 0;
    var failed = 0;
    var firstReason = "";
    for (var i = 0; i < paths.length; i++) {
      try {
        var res = await work(paths[i], selected[paths[i]] === true);
        if (res === "skip") skipped++;
      } catch (e) {
        failed++;
        if (!firstReason) firstReason = paths[i] + ": " + e.message;
      }
    }
    var msg = label + ": " + paths.length + " requested";
    if (skipped) msg += ", " + skipped + " skipped";
    if (failed) msg += ", " + failed + " failed: " + firstReason;
    showAlert(msg, failed > 0);
    return failed;
  }

  function baseName(path) { return path.split("/").pop(); }

  /* The dialogs live in folderpicker.js; a page that lost it says so instead of doing nothing. */
  function dialogs() {
    if (window.FsaDialogs) return window.FsaDialogs;
    showAlert("The folder picker script did not load: reload the page.", true);
    return null;
  }

  async function reloadAfter() {
    selected = {};
    await loadDir(currentPath, true);
  }

  /* Move or copy one item into a folder; a name already there is an error of that item only. */
  function placeInto(op, src, folder) {
    var dst = joinPath(folder, baseName(src));
    if (dst === src) {
      if (op === "move") return Promise.resolve("skip");
      dst = src + ".copy";
    }
    return apiJson("POST", op, "", { source: src, destination: dst }).then(function () { return "ok"; });
  }

  /* Blocked in the picker: a folder cannot go into itself, nor below itself. */
  function folderSources(paths) {
    var out = [];
    for (var i = 0; i < paths.length; i++) if (shown[paths[i]] === true || selected[paths[i]] === true) out.push(paths[i]);
    return out;
  }

  async function chooseFolder(title, label, sources) {
    var d = dialogs();
    if (!d) return null;
    return d.pickFolder({ mount: mount, start: currentPath, blocked: folderSources(sources), title: title, selectLabel: label });
  }

  async function bulkDelete(paths) {
    var d = dialogs();
    if (!d) return;
    var dirs = folderSources(paths).length;
    var text = "Move " + paths.length + " item" + (paths.length === 1 ? "" : "s") + " to the trash" +
      (dirs ? " (" + dirs + " folder" + (dirs === 1 ? "" : "s") + " with everything inside)" : "") + "? You can restore them from the trash.";
    if (!(await d.confirm("Delete the selection", text, "Delete", true))) return;
    await runBulk("Delete", paths, function (p, isDir) {
      return apiJson("POST", "delete", "", { path: p, recursive: isDir }).then(function () { return "ok"; });
    });
    await reloadAfter();
  }

  async function bulkInfo(paths) {
    var d = dialogs();
    if (!d) return;
    if (paths.length > MAX_INFO_PATHS) {
      showAlert("Info reads at most " + MAX_INFO_PATHS + " items at once; " + paths.length + " are selected.", true);
      return;
    }
    try {
      var qs = paths.map(function (p) { return "path=" + encodeURIComponent(p); }).join("&");
      var r = await apiJson("GET", "selection-info", qs);
      var rows = [
        ["Files", r.files], ["Folders", r.folders], ["Total size", fmtSize(r.bytes)],
        ["Up to date (converted metadata current, or nothing to convert)", r.up_to_date + " of " + r.files],
        ["Searchable (search entries)", r.searchable + " of " + r.files],
        ["No longer there", r.missing]
      ];
      var html = "<table><tbody>";
      for (var i = 0; i < rows.length; i++) html += "<tr><th scope=\"row\">" + escapeHtml(rows[i][0]) + "</th><td>" + escapeHtml(rows[i][1]) + "</td></tr>";
      d.modal({ title: "Selection info", html: html + "</tbody></table>", actions: [{ id: "ok", label: "Close", primary: true, tip: "Close this window" }] });
      showAlert("Info: " + paths.length + " requested", false);
    } catch (e) { showAlert("Info: " + paths.length + " requested, 1 failed: " + e.message, true); }
  }

  async function bulkDownload(paths) {
    try {
      var r = await apiJson("POST", "export-zip", "", { paths: paths });
      showAlert("Download all: " + paths.length + " requested", false);
      selected = {};
      refreshBulk();
      if (r && r.url) window.location.href = r.url;
    } catch (e) { showAlert("Download all: " + paths.length + " requested, 1 failed: " + e.message, true); }
  }

  async function bulkMove(paths) {
    var dest = await chooseFolder("Move to a folder", "Move here", paths);
    if (!dest) return;
    await runBulk("Move", paths, function (p) { return placeInto("move", p, dest); });
    await reloadAfter();
  }

  async function bulkRecalc(paths, kind) {
    var label = kind === "conversion" ? "Reconvert" : "Recalculate search";
    await runBulk(label, paths, function (p, isDir) {
      if (isDir || (kind === "conversion" && !isConvertible(baseName(p)))) return Promise.resolve("skip");
      return apiJson("POST", "recalculate", "path=" + encodeURIComponent(p) + "&kind=" + kind).then(function () { return "ok"; });
    });
    await reloadAfter();
  }

  async function rowPlace(op, src) {
    var isDir = shown[src] === true;
    var dest = await chooseFolder(op === "move" ? "Move to a folder" : "Copy to a folder", op === "move" ? "Move here" : "Copy here", isDir ? [src] : []);
    if (!dest) return;
    try {
      var res = await placeInto(op, src, dest);
      showAlert(res === "skip" ? "Already in that folder." : (op === "move" ? "Moved." : "Copied."), false);
      await loadDir(currentPath);
    } catch (e) { showAlert(e.message, true); }
  }

  async function newFolderModal() {
    var d = dialogs();
    if (!d) return;
    var made = await d.newFolder({ mount: mount, parent: currentPath });
    if (!made) return;
    showAlert("Folder ready: " + made, false);
    await loadDir(currentPath);
  }

  if (tbodyEl) {
    tbodyEl.addEventListener("change", function (ev) {
      var box = ev.target;
      if (!box || !box.hasAttribute || !box.hasAttribute("data-select")) return;
      setSelected(box.getAttribute("data-select"), box.checked);
      refreshBulk();
    });
    // Ctrl or cmd click on a row ticks it; a plain click keeps its usual meaning.
    tbodyEl.addEventListener("click", function (ev) {
      if (!(ev.ctrlKey || ev.metaKey)) return;
      var target = ev.target;
      if (target.closest && target.closest("button, a, input")) return;
      var row = target.closest ? target.closest("tr[data-row]") : null;
      if (!row) return;
      var path = row.getAttribute("data-row");
      setSelected(path, selected[path] === undefined);
      refreshBulk();
    });
  }
  if (selectAll) {
    selectAll.addEventListener("change", function () {
      var paths = Object.keys(shown);
      for (var i = 0; i < paths.length; i++) setSelected(paths[i], selectAll.checked);
      refreshBulk();
    });
  }
  if (bulkBar) {
    bulkBar.addEventListener("click", function (ev) {
      var btn = ev.target.closest ? ev.target.closest("[data-bulk]") : null;
      if (!btn) return;
      var paths = selectedPaths();
      if (!paths.length) return;
      var which = btn.getAttribute("data-bulk");
      if (which === "clear") { selected = {}; refreshBulk(); }
      else if (which === "delete") bulkDelete(paths);
      else if (which === "info") bulkInfo(paths);
      else if (which === "download") bulkDownload(paths);
      else if (which === "move") bulkMove(paths);
      else if (which === "reconvert") bulkRecalc(paths, "conversion");
      else if (which === "reindex") bulkRecalc(paths, "search_index");
    });
  }

  panel.addEventListener("click", async function (ev) {
    var more = ev.target && ev.target.closest ? ev.target.closest("[data-more]") : null;
    if (more) { openSheet(more.getAttribute("data-more")); return; }
    // The backdrop, or an entry after it ran: the sheet goes away, an entry's own handler goes on below.
    if (ev.target && ev.target.closest && ev.target.closest("[data-sheet-close]")) closeSheet();
    var t = ev.target && ev.target.closest
      ? ev.target.closest("[data-nav],[data-preview],[data-meta],[data-recalc-index],[data-recalc-conv],[data-rename],[data-move],[data-copy],[data-delete]")
      : null;
    if (!t) return;
    if (t.hasAttribute("data-nav")) {
      await loadDir(t.getAttribute("data-nav"));
    } else if (t.hasAttribute("data-preview")) {
      var pvPath = t.getAttribute("data-preview");
      openFile(pvPath, fileSizes[pvPath] || Number(t.getAttribute("data-size") || "0"));
    } else if (t.hasAttribute("data-meta")) {
      openFile(t.getAttribute("data-meta"), 0, "meta");
    } else if (t.hasAttribute("data-recalc-index") || t.hasAttribute("data-recalc-conv")) {
      var conv = t.hasAttribute("data-recalc-conv");
      var rpath = t.getAttribute(conv ? "data-recalc-conv" : "data-recalc-index");
      try {
        await apiJson("POST", "recalculate", "path=" + encodeURIComponent(rpath) + "&kind=" + (conv ? "conversion" : "search_index"));
        showAlert(conv ? "Conversion requested: " + rpath : "Search entries queued: " + rpath, false);
        await loadDir(currentPath);
      } catch (e) { showAlert(e.message, true); }
    } else if (t.hasAttribute("data-rename")) {
      var src = t.getAttribute("data-rename");
      var base = src.split("/").pop();
      var nextName = window.prompt("New name:", base);
      if (!nextName || nextName === base) return;
      var parent = src.slice(0, src.length - base.length) || "/";
      try {
        await apiJson("POST", "move", "", { source: src, destination: joinPath(parent, nextName) });
        showAlert("Renamed.", false);
        await loadDir(currentPath);
      } catch (e) { showAlert(e.message, true); }
    } else if (t.hasAttribute("data-move")) {
      await rowPlace("move", t.getAttribute("data-move"));
    } else if (t.hasAttribute("data-copy")) {
      await rowPlace("copy", t.getAttribute("data-copy"));
    } else if (t.hasAttribute("data-delete")) {
      var dsrc = t.getAttribute("data-delete");
      var isDir = t.getAttribute("data-dir") === "1";
      try {
        await apiJson("POST", "delete", "", { path: dsrc, recursive: isDir });
        showAlert("Moved to trash: " + dsrc, false);
        await loadDir(currentPath);
      } catch (e) { showAlert(e.message, true); }
    }
  });

  if (uploadInput) {
    uploadInput.addEventListener("change", function () {
      uploadFiles(uploadInput.files);
      uploadInput.value = "";
    });
  }

  if (dropZone) {
    dropZone.addEventListener("dragover", function (ev) { ev.preventDefault(); });
    dropZone.addEventListener("drop", function (ev) {
      ev.preventDefault();
      if (ev.dataTransfer && ev.dataTransfer.files) uploadFiles(ev.dataTransfer.files);
    });
  }

  if (mkdirBtn) mkdirBtn.addEventListener("click", newFolderModal);

  if (searchForm) {
    searchForm.addEventListener("submit", async function (ev) {
      ev.preventDefault();
      var q = (searchInput && searchInput.value.trim()) || "";
      var mode = (searchMode && searchMode.value) || "glob";
      if (!q) return;
      showAlert("", false);
      try {
        var data;
        if (mode === "search" && searchEnabled) {
          data = await apiJson("GET", "search", "query=" + encodeURIComponent(q));
        } else if (mode === "grep") {
          data = await apiJson("GET", "grep", "pattern=" + encodeURIComponent(q));
        } else {
          data = await apiJson("GET", "glob", "pattern=" + encodeURIComponent(q));
        }
        var items = (data && (data.matches || data.paths || data.results || [])) || [];
        if (!searchResults) return;
        if (!items.length) {
          searchResults.innerHTML = "<p class=\"muted\">No matches.</p>";
          return;
        }
        var html = "<ul>";
        for (var i = 0; i < items.length; i++) {
          var it = items[i];
          var p = typeof it === "string" ? it : (it.path || it.file || "");
          var snippet = (typeof it === "object" && (it.line || it.snippet || it.text)) ? (" : " + escapeHtml(String(it.line || it.snippet || it.text).slice(0, 120))) : "";
          html += "<li><button type=\"button\" class=\"btn sm\" data-preview=\"" + escapeHtml(p) + "\">" + escapeHtml(p) + "</button><span class=\"muted\">" + snippet + "</span></li>";
        }
        html += "</ul>";
        searchResults.innerHTML = html;
      } catch (e) {
        showAlert(e.message, true);
      }
    });
  }

  loadDir("/");
})();
