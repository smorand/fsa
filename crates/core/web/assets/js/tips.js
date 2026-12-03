(function () {
  "use strict";
  var bubble = null;
  var timer = null;

  function hide() {
    if (timer) clearTimeout(timer);
    timer = null;
    if (bubble) bubble.remove();
    bubble = null;
  }

  function show(el) {
    hide();
    var text = el.getAttribute("data-tip");
    if (!text) return;
    bubble = document.createElement("div");
    bubble.className = "tip-bubble";
    bubble.setAttribute("role", "tooltip");
    bubble.textContent = text;
    document.body.appendChild(bubble);
    var r = el.getBoundingClientRect();
    var b = bubble.getBoundingClientRect();
    var left = Math.min(Math.max(8, r.left + r.width / 2 - b.width / 2), window.innerWidth - b.width - 8);
    var top = r.top - b.height - 8;
    if (top < 8) top = r.bottom + 8;
    bubble.style.left = left + "px";
    bubble.style.top = top + "px";
  }

  function tipOf(ev) {
    return ev.target && ev.target.closest ? ev.target.closest(".tip") : null;
  }

  function arm(ev) {
    var el = tipOf(ev);
    if (!el) return;
    hide();
    timer = setTimeout(function () {
      show(el);
    }, 1000);
  }

  document.addEventListener("mouseover", arm);
  document.addEventListener("focusin", arm);
  document.addEventListener("mouseout", function (ev) {
    if (tipOf(ev)) hide();
  });
  document.addEventListener("focusout", function (ev) {
    if (tipOf(ev)) hide();
  });
  document.addEventListener("scroll", hide, true);
  document.addEventListener("keydown", function (ev) {
    if (ev.key === "Escape") hide();
  });
})();
