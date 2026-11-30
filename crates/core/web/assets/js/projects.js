(function () {
  "use strict";
  var sels = document.querySelectorAll("select[data-autosubmit]");
  for (var i = 0; i < sels.length; i++) {
    sels[i].addEventListener("change", function (ev) {
      var f = ev.target.form;
      if (f && ev.target.value) f.submit();
    });
  }
})();
