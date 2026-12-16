// Storage screen: a form shows the fields of the kind that is selected and posts only those.
(function () {
  function sync(select) {
    var form = select.closest('form');
    if (!form) return;
    form.querySelectorAll('[data-kind-fields]').forEach(function (block) {
      var off = block.getAttribute('data-kind-fields') !== select.value;
      block.hidden = off;
      block.querySelectorAll('input, select, textarea').forEach(function (el) {
        el.disabled = off;
      });
    });
  }
  document.addEventListener('change', function (e) {
    var select = e.target.closest ? e.target.closest('select[data-kind-select]') : null;
    if (select) sync(select);
  });
  document.querySelectorAll('select[data-kind-select]').forEach(sync);
})();
