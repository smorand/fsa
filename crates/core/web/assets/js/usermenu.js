(function () {
  "use strict";
  var overlay = document.getElementById("user-modal");
  var title = document.getElementById("user-modal-title");
  var body = document.getElementById("user-modal-body");

  /* The floating theme bar of the design is replaced by the Theme entries of the person menu:
     the bar is hidden and each entry presses the matching bar button. */
  var ICONS = { light: "sun", dark: "moon" };
  document.addEventListener("DOMContentLoaded", function () {
    var bar = document.querySelector(".proposal-bar");
    if (!bar) return;
    bar.hidden = true;
    bar.style.display = "none";
    var menu = document.querySelector(".dd .menu");
    if (!menu) return;
    var buttons = bar.querySelectorAll("button[data-t]");
    var anchor = menu.querySelector(".sep");
    var items = [];
    function mark() {
      for (var i = 0; i < items.length; i++) {
        var on = bar.querySelector('button[data-t="' + items[i].key + '"]').classList.contains("on");
        items[i].check.textContent = on ? "\u2713" : "";
      }
    }
    function put(el) {
      if (anchor) menu.insertBefore(el, anchor);
      else menu.appendChild(el);
    }
    var lead = document.createElement("div");
    lead.className = "sep";
    put(lead);
    var lbl = document.createElement("div");
    lbl.className = "lbl";
    lbl.textContent = "Theme";
    put(lbl);
    buttons.forEach(function (b) {
      var key = b.getAttribute("data-t");
      var item = document.createElement("button");
      item.type = "button";
      item.setAttribute("role", "menuitemradio");
      item.innerHTML = '<svg class="ico" aria-hidden="true"><use href="#i-' + (ICONS[key] || "palette") +
        '"/></svg><span></span><span class="kbd"></span>';
      item.children[1].textContent = b.textContent;
      item.addEventListener("click", function () {
        b.click();
        mark();
      });
      put(item);
      items.push({ key: key, check: item.children[2] });
    });
    mark();
  });

  if (!overlay) return;

  document.addEventListener("click", function (ev) {
    var a = ev.target.closest ? ev.target.closest("a[data-modal]") : null;
    if (!a || ev.metaKey || ev.ctrlKey || ev.shiftKey) return;
    ev.preventDefault();
    var pick = a.getAttribute("data-pick") || "";
    fetch(a.getAttribute("href"), { credentials: "same-origin", headers: { Accept: "text/html" } })
      .then(function (r) {
        if (!r.ok) throw new Error("HTTP " + r.status);
        return r.text();
      })
      .then(function (html) {
        var doc = new DOMParser().parseFromString(html, "text/html");
        var src = pick ? doc.getElementById(pick) : doc.querySelector("main.content");
        if (!src) throw new Error("missing content");
        if (!pick) {
          var head = src.querySelector(".page-head");
          if (head) head.remove();
        }
        title.textContent = a.getAttribute("data-modal") || "";
        body.innerHTML = src.innerHTML;
        overlay.classList.add("open");
      })
      .catch(function () {
        window.location.href = a.getAttribute("href");
      });
  });
})();
