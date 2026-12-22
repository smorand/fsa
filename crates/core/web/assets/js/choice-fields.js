// Settings windows: a field that only matters for one value of a choice is shown only then.
// The server writes the first state; this follows the choice while it is changed. Hidden fields
// are still posted with their stored value, so a change of one choice never loses the others.
(function () {
  function apply(form, name, value) {
    form.querySelectorAll('[data-when-field="' + name + '"]').forEach(function (el) {
      el.hidden = el.getAttribute('data-when-values').split(',').indexOf(value) < 0;
    });
  }
  document.addEventListener('change', function (e) {
    var select = e.target;
    if (select.tagName === 'SELECT' && select.name && select.form) {
      apply(select.form, select.name, select.value);
    }
  });
})();
