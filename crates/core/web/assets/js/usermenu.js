(function () {
  "use strict";
  var overlay = document.getElementById("user-modal");
  if (!overlay) return;
  var title = document.getElementById("user-modal-title");
  var body = document.getElementById("user-modal-body");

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
