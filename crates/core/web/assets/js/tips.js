(function () {
  "use strict";
  // One delay for every tooltip, so the screens feel the same.
  var DELAY_MS = 1000;
  var bubble = null;
  var timer = null;
  var current = null;

  function hide() {
    if (timer) clearTimeout(timer);
    timer = null;
    if (bubble) bubble.remove();
    bubble = null;
    current = null;
  }

  function show(el) {
    hide();
    var text = el.getAttribute("data-tip");
    if (!text) return;
    bubble = document.createElement("div");
    bubble.className = "tip-bubble";
    bubble.setAttribute("role", "tooltip");
    // textContent, never HTML: the text may come from data.
    bubble.textContent = text;
    document.body.appendChild(bubble);
    current = el;
    var r = el.getBoundingClientRect();
    var b = bubble.getBoundingClientRect();
    var left = Math.min(Math.max(8, r.left + r.width / 2 - b.width / 2), window.innerWidth - b.width - 8);
    var top = r.top - b.height - 8;
    if (top < 8) top = r.bottom + 8;
    top = Math.max(8, Math.min(top, window.innerHeight - b.height - 8));
    bubble.style.left = left + "px";
    bubble.style.top = top + "px";
  }

  // The native tooltip is black and slow: its text moves to data-tip and the attribute goes.
  function convert(el) {
    if (!el || el.nodeType !== 1 || !el.hasAttribute("title")) return;
    if (el.tagName === "IFRAME" || el.tagName === "ABBR" || el.closest("svg")) return;
    var text = el.getAttribute("title");
    el.removeAttribute("title");
    if (!text) return;
    if (!el.hasAttribute("data-tip")) el.setAttribute("data-tip", text);
    if (!el.hasAttribute("aria-label") && !(el.textContent || "").trim()) el.setAttribute("aria-label", text);
  }

  function convertTree(root) {
    if (!root || root.nodeType !== 1) return;
    convert(root);
    var all = root.querySelectorAll("[title]");
    for (var i = 0; i < all.length; i++) convert(all[i]);
  }

  function tipOf(ev) {
    return ev.target && ev.target.closest ? ev.target.closest("[data-tip]") : null;
  }

  function arm(ev) {
    var el = tipOf(ev);
    if (!el) return;
    if (el === current) return;
    hide();
    timer = setTimeout(function () {
      show(el);
    }, DELAY_MS);
  }

  convertTree(document.documentElement);
  new MutationObserver(function (list) {
    for (var i = 0; i < list.length; i++) {
      var m = list[i];
      if (m.type === "attributes") convert(m.target);
      else for (var j = 0; j < m.addedNodes.length; j++) convertTree(m.addedNodes[j]);
      for (var k = 0; k < m.removedNodes.length; k++) {
        if (current && !document.contains(current)) hide();
      }
    }
  }).observe(document.documentElement, {
    childList: true,
    subtree: true,
    attributes: true,
    attributeFilter: ["title"],
  });

  document.addEventListener("mouseover", arm);
  document.addEventListener("focusin", arm);
  document.addEventListener("mouseout", function (ev) {
    if (tipOf(ev)) hide();
  });
  document.addEventListener("focusout", function (ev) {
    if (tipOf(ev)) hide();
  });
  document.addEventListener("mousedown", hide, true);
  document.addEventListener("click", hide, true);
  document.addEventListener("scroll", hide, true);
  document.addEventListener("keydown", function (ev) {
    if (ev.key === "Escape") hide();
  });
})();
