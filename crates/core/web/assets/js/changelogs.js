/* SPEC-0133 FR-5: the Change logs screen. Reads GET /api/admin/activity (merged file
   activity and setting changes) and fills the table; filters live in a modal, active
   ones show as removable chips, "Load more" follows the marker. Every value reaches
   the page through textContent, never as markup. No inline script, no inline style. */
(function () {
  "use strict";

  var root = document.getElementById("cl-root");
  if (!root) return;
  var form = document.getElementById("cl-form");
  var body = document.getElementById("cl-body");
  var more = document.getElementById("cl-more");
  var chips = document.getElementById("cl-chips");
  var empty = document.getElementById("cl-empty");
  var trunc = document.getElementById("cl-trunc");
  var table = document.getElementById("cl-table");
  var marker = "";
  var filters = {};

  var LABELS = { from: "From", to: "To", person: "User", op: "Action", project: "Project",
    target: "Target", case: "Case", kind: "Type" };

  function selected(id) {
    var out = [];
    var opts = document.getElementById(id).options;
    for (var i = 0; i < opts.length; i++) if (opts[i].selected) out.push(opts[i].value);
    return out;
  }

  function readForm() {
    var f = {};
    ["from", "to", "target"].forEach(function (k) {
      var v = document.getElementById("cl-" + k).value.trim();
      if (v) f[k] = [v];
    });
    if (f.target && document.getElementById("cl-case").checked) f["case"] = ["1"];
    var kind = document.getElementById("cl-kind").value;
    if (kind !== "all") f.kind = [kind];
    ["person", "op", "project"].forEach(function (k) {
      var v = selected("cl-" + k);
      if (v.length) f[k] = v;
    });
    return f;
  }

  function query(extra) {
    var p = new URLSearchParams();
    Object.keys(filters).forEach(function (k) {
      filters[k].forEach(function (v) { p.append(k, v); });
    });
    if (extra) p.set("marker", extra);
    return p.toString();
  }

  function cell(tr, text) {
    var td = document.createElement("td");
    td.textContent = text;
    tr.appendChild(td);
  }

  function addRow(e) {
    var tr = document.createElement("tr");
    cell(tr, e.at);
    cell(tr, e.person);
    cell(tr, e.op);
    cell(tr, e.project);
    cell(tr, e.path);
    cell(tr, e.detail);
    cell(tr, e.source === "setting" ? "Setting" : "File");
    body.appendChild(tr);
  }

  function showError(text) {
    empty.hidden = false;
    var h = empty.querySelector("p");
    if (h) h.textContent = text;
  }

  function load(append) {
    return fetch(root.getAttribute("data-endpoint") + "?" + query(append ? marker : ""), {
      credentials: "same-origin",
      headers: { Accept: "application/json" }
    }).then(function (res) {
      return res.json().then(function (data) { return { ok: res.ok, data: data }; });
    }).then(function (r) {
      if (!r.ok) {
        var msg = r.data && (r.data.message || r.data.error);
        showError(typeof msg === "string" ? msg : "The search failed.");
        more.hidden = true;
        return;
      }
      if (!append) body.textContent = "";
      r.data.entries.forEach(addRow);
      marker = r.data.marker || "";
      more.hidden = !marker;
      trunc.hidden = !r.data.truncated;
      var none = body.children.length === 0;
      empty.hidden = !none;
      table.hidden = none;
    }).catch(function () { showError("The search failed."); });
  }

  function paintChips() {
    chips.textContent = "";
    Object.keys(filters).forEach(function (k) {
      if (k === "case") return;
      filters[k].forEach(function (v) {
        var chip = document.createElement("span");
        chip.className = "chip";
        chip.textContent = LABELS[k] + ": " + v;
        var x = document.createElement("button");
        x.type = "button";
        x.className = "btn icon sm ghost";
        x.textContent = "x";
        x.setAttribute("aria-label", "Remove this filter");
        x.setAttribute("data-tip", "Remove this filter");
        x.addEventListener("click", function () { removeFilter(k, v); });
        chip.appendChild(x);
        chips.appendChild(chip);
      });
    });
  }

  function removeFilter(k, v) {
    filters[k] = filters[k].filter(function (x) { return x !== v; });
    if (!filters[k].length) delete filters[k];
    if (k === "target") delete filters["case"];
    syncForm();
    paintChips();
    load(false);
  }

  function syncForm() {
    ["from", "to", "target"].forEach(function (k) {
      document.getElementById("cl-" + k).value = filters[k] ? filters[k][0] : "";
    });
    document.getElementById("cl-case").checked = !!filters["case"];
    document.getElementById("cl-kind").value = filters.kind ? filters.kind[0] : "all";
    ["person", "op", "project"].forEach(function (k) {
      var opts = document.getElementById("cl-" + k).options;
      for (var i = 0; i < opts.length; i++) {
        opts[i].selected = !!filters[k] && filters[k].indexOf(opts[i].value) >= 0;
      }
    });
  }

  function fill(id, values) {
    var sel = document.getElementById(id);
    sel.textContent = "";
    values.forEach(function (v) {
      var o = document.createElement("option");
      o.value = v;
      o.textContent = v;
      sel.appendChild(o);
    });
  }

  function closeModal() {
    var ov = form.closest(".overlay");
    if (ov) ov.classList.remove("open");
  }

  form.addEventListener("submit", function (ev) {
    ev.preventDefault();
    filters = readForm();
    paintChips();
    closeModal();
    load(false);
  });
  document.getElementById("cl-reset").addEventListener("click", function () {
    filters = {};
    syncForm();
    paintChips();
    closeModal();
    load(false);
  });
  more.addEventListener("click", function () { load(true); });

  fetch(root.getAttribute("data-facets"), { credentials: "same-origin" })
    .then(function (res) { return res.ok ? res.json() : { persons: [], ops: [], projects: [] }; })
    .then(function (f) {
      fill("cl-person", f.persons || []);
      fill("cl-op", f.ops || []);
      fill("cl-project", f.projects || []);
    })
    .catch(function () {});
  load(false);
})();
