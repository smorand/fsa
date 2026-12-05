(function () {
  "use strict";

  var panel = document.getElementById("files-panel");
  if (!panel) return;

  var mount = panel.getAttribute("data-mount") || "";
  var searchEnabled = panel.getAttribute("data-search-enabled") === "true";
  var currentPath = "/";

  var alertBox = document.getElementById("exp-alert");
  var breadcrumbEl = document.getElementById("exp-breadcrumb");
  var tbodyEl = document.getElementById("exp-tbody");
  var uploadInput = document.getElementById("exp-upload-input");
  var dropZone = document.getElementById("exp-drop-zone");
  var mkdirForm = document.getElementById("exp-mkdir-form");
  var mkdirInput = document.getElementById("exp-mkdir-name");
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
    var html = "<button type=\"button\" class=\"btn sm\" data-nav=\"/\">/</button>";
    var acc = "";
    for (var i = 0; i < parts.length; i++) {
      acc += "/" + parts[i];
      html += " <span class=\"muted\">/</span> <button type=\"button\" class=\"btn sm\" data-nav=\"" +
        escapeHtml(acc) + "\">" + escapeHtml(parts[i]) + "</button>";
    }
    breadcrumbEl.innerHTML = html;
    if (zipLink) {
      zipLink.href = apiUrl("download-zip", "path=" + encodeURIComponent(currentPath));
    }
  }

  async function loadDir(path) {
    currentPath = path || "/";
    renderBreadcrumb();
    showAlert("", false);
    try {
      var data = await apiJson("GET", "list", "path=" + encodeURIComponent(currentPath));
      renderEntries((data && data.entries) || []);
    } catch (e) {
      showAlert(e.message, true);
    }
  }

  /* Icon only buttons: the native tooltip (title) appears after about one second of hover. */
  function ico(name) {
    return "<svg class=\"ico\" aria-hidden=\"true\"><use href=\"#i-" + name + "\"/></svg>";
  }
  function iconLink(href, icon, label) {
    return "<a class=\"btn icon sm ghost\" href=\"" + escapeHtml(href) + "\" title=\"" + escapeHtml(label) +
      "\" aria-label=\"" + escapeHtml(label) + "\">" + ico(icon) + "</a>";
  }
  function iconBtn(attr, value, icon, label, extra) {
    return "<button type=\"button\" class=\"btn icon sm" + (extra ? "" : " ghost") + (extra || "") + "\" " + attr + "=\"" + escapeHtml(value) +
      "\" title=\"" + escapeHtml(label) + "\" aria-label=\"" + escapeHtml(label) + "\">" + ico(icon) + "</button>";
  }

  var fileSizes = {};
  var companions = {};
  var showCompanions = false;
  function ensureCompanionToggle() {
    if (document.getElementById("exp-show-companions") || !tbodyEl) return;
    var table = tbodyEl.closest("table");
    if (!table || !table.parentNode) return;
    var label = document.createElement("label");
    label.className = "check";
    label.innerHTML = "<input type=\"checkbox\" id=\"exp-show-companions\"> Show the converted Markdown files";
    table.parentNode.insertBefore(label, table);
    label.firstChild.addEventListener("change", function (ev) {
      showCompanions = !!ev.target.checked;
      loadDir(currentPath);
    });
  }
  /* The documents a converter is offered (the server's built in list; it refuses the rest). */
  var CONVERTIBLE = /\.(pptx|pptm|potx|ppsx|ppt|docx|doc|pdf|mp3|m4a|wav|ogg|flac|aac|opus|wma|mp4|mov|mkv|webm|avi|m4v|mpeg|mpg)$/i;
  function isConvertible(name) { return CONVERTIBLE.test(name); }
  function renderEntries(entries) {
    if (!tbodyEl) return;
    if (!entries.length) {
      tbodyEl.innerHTML = "<tr><td colspan=\"4\" class=\"muted\">Empty folder.</td></tr>";
      return;
    }
    var rows = "";
    // A converted document keeps its Markdown next to it. That file is the metadata of the
    // document (see its File metadata and Preview), so it is folded away unless asked for.
    companions = {};
    var folded = {};
    var names = {};
    for (var n = 0; n < entries.length; n++) if (entries[n].kind !== "dir") names[entries[n].name] = true;
    for (var c = 0; c < entries.length; c++) {
      var ce = entries[c];
      if (ce.kind === "dir" || !isConvertible(ce.name)) continue;
      var stem = ce.name.replace(/\.[^.]+$/, "");
      if (names[stem + ".md"]) {
        companions[joinPath(currentPath, ce.name)] = joinPath(currentPath, stem + ".md");
        folded[stem + ".md"] = true;
      }
    }
    ensureCompanionToggle();
    for (var i = 0; i < entries.length; i++) {
      var e = entries[i];
      if (folded[e.name] && !showCompanions) continue;
      var full = joinPath(currentPath, e.name);
      var encFull = encodeURIComponent(full);
      var encMount = encodeURIComponent(mount);
      var isDir = e.kind === "dir";
      var label = isDir ? (escapeHtml(e.name) + "/") : escapeHtml(e.name);
      // A folder is entered by its name; a file is only named, its actions are the icons.
      fileSizes[full] = e.size || 0;
      var openBtn = isDir
        ? "<button type=\"button\" class=\"btn sm\" data-nav=\"" + escapeHtml(full) + "\">" + label + "</button>"
        : "<strong class=\"file-name\">" + label + "</strong>";
      var downloadHref = isDir
        ? apiUrl("download-zip", "path=" + encFull)
        : apiUrl("download", "path=" + encFull);
      rows += "<tr>" +
        "<td>" + openBtn + (isDir ? "" : " <span data-conv-path=\"" + escapeHtml(full) + "\"></span>") + "</td>" +
        "<td>" + (isDir ? "Folder" : escapeHtml(fmtSize(e.size))) + "</td>" +
        "<td>" + escapeHtml(e.mtime ? new Date(e.mtime * 1000).toISOString().slice(0, 19).replace("T", " ") : "") + "</td>" +
        "<td><div class=\"row\">" +
          iconLink(downloadHref, "download", "Download") +
          (isDir ? "" : iconBtn("data-preview", full, "eye", "Preview")) +
          (isDir ? "" : iconBtn("data-meta", full, "file-text", "File metadata")) +
          (isDir ? "" : iconBtn("data-recalc-index", full, "database", "Recalculate the search entries")) +
          (isDir || !isConvertible(e.name) ? "" : iconBtn("data-recalc-conv", full, "refresh", "Convert the document again")) +
          iconBtn("data-rename", full, "edit", "Rename") +
          iconBtn("data-move", full, "arrow-right", "Move") +
          iconBtn("data-copy", full, "copy", "Copy") +
          iconBtn("data-delete", full, "trash", "Delete (to trash)", " danger\" data-dir=\"" + (isDir ? "1" : "0")) +
        "</div></td></tr>";
    }
    tbodyEl.innerHTML = rows;
    watchConversions();
  }

  /* The state of the documents a doco converter works on (conversion.js). A finished
     conversion adds its companion file, so the folder is read again. */
  function watchConversions() {
    if (!window.FsaConversion || !tbodyEl) return;
    window.FsaConversion.scan(tbodyEl, mount, function () {
      loadDir(currentPath);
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
      "<button type=\"button\" class=\"btn icon sm ghost\" data-close aria-label=\"Close\" title=\"Close\">" + ico("x") + "</button></div>" +
      "<div class=\"modal-b col\"><div class=\"row\" id=\"exp-modal-actions\"></div><div id=\"exp-modal-body\"></div></div></div>";
    document.body.appendChild(fileModal);
    fileBody = document.getElementById("exp-modal-body");
    fileTitle = document.getElementById("exp-modal-title");
    fileActions = document.getElementById("exp-modal-actions");
  }

  function openFile(path, size, view, previewPath) {
    ensureModal();
    var encPath = encodeURIComponent(path);
    fileTitle.textContent = path;
    fileActions.innerHTML = "";
    fileModal.classList.add("open");
    if (view === "meta") showMetadata(path);
    else showPreview(previewPath || path, previewPath ? 0 : size);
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

  panel.addEventListener("click", async function (ev) {
    var t = ev.target && ev.target.closest
      ? ev.target.closest("[data-nav],[data-preview],[data-meta],[data-recalc-index],[data-recalc-conv],[data-rename],[data-move],[data-copy],[data-delete]")
      : null;
    if (!t) return;
    if (t.hasAttribute("data-nav")) {
      await loadDir(t.getAttribute("data-nav"));
    } else if (t.hasAttribute("data-preview")) {
      var pvPath = t.getAttribute("data-preview");
      openFile(pvPath, fileSizes[pvPath] || Number(t.getAttribute("data-size") || "0"), undefined, companions[pvPath]);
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
      var msrc = t.getAttribute("data-move");
      var mdst = window.prompt("Move to destination path:", msrc);
      if (!mdst || mdst === msrc) return;
      try {
        await apiJson("POST", "move", "", { source: msrc, destination: mdst });
        showAlert("Moved.", false);
        await loadDir(currentPath);
      } catch (e) { showAlert(e.message, true); }
    } else if (t.hasAttribute("data-copy")) {
      var csrc = t.getAttribute("data-copy");
      var cdst = window.prompt("Copy to destination path:", csrc + ".copy");
      if (!cdst) return;
      try {
        await apiJson("POST", "copy", "", { source: csrc, destination: cdst });
        showAlert("Copied.", false);
        await loadDir(currentPath);
      } catch (e) { showAlert(e.message, true); }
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

  if (mkdirForm) {
    mkdirForm.addEventListener("submit", async function (ev) {
      ev.preventDefault();
      var name = (mkdirInput && mkdirInput.value.trim()) || "";
      if (!name) return;
      try {
        await apiJson("POST", "mkdir", "", { path: joinPath(currentPath, name), parents: true });
        mkdirInput.value = "";
        showAlert("Folder created.", false);
        await loadDir(currentPath);
      } catch (e) { showAlert(e.message, true); }
    });
  }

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
