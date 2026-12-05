# SPEC-0131: one tooltip everywhere (part 1/3 of the explorer and logs UX run)

Status: specified. Nature: FEAT (UI). Approved at C1 and C2 of the /sdlc-auto run.

## Context
`web/assets/js/tips.js` shows the white rounded bubble after 1000 ms for `.tip` icons (`data-tip`). Buttons and icons also carry a native `title=` attribute, so the browser draws its own black one line tooltip after about 1 to 2 s, in addition or instead. Many buttons have neither (explorer actions, Users row actions, forms).

## Requirements
- FR-1 Exactly one tooltip presentation: the white bubble of `tips.js`, after 1000 ms (one constant `DELAY_MS`) of hover or focus, for every element carrying `data-tip` OR a `title` attribute. The native black tooltip never shows: `tips.js` moves every `title` into `data-tip` (and keeps `aria-label` = the text when none) at load and for nodes added later (MutationObserver on childList, subtree, and on the attribute `title`), including modals and rows rendered by JS (`explorer.js` etc.).
- FR-2 Server side: no screen renders `title=` on a button or icon any more; the helper functions (`app_shell::tip`, `modal_trigger`, `confirm_icon`, `icon_post`, converters row buttons, explorer `iconBtn`/`iconLink`) emit `data-tip` (+ `aria-label`). A new helper `app_shell::tipped(text, html)` may wrap other elements.
- FR-3 Coverage: every action button or icon of these screens has an explanation in the same style: explorer rows and toolbar (upload, new folder, search, zip, breadcrumb buttons), Users row actions (Disable, Enable, Make administrator, Remove administrator, Reset password, Reset two factor, New user), Models and Converters tables and their New buttons, project tabs actions (Members add/remove/transfer, save buttons that are icon only), Change logs, the person menu items. Text buttons whose label says it all need none; icon only buttons always do. Texts are short English sentences that say what the action does and its effect.
- FR-4 Behavior: bubble hides on mouse leave, blur, Escape, scroll, click and when the element is removed; it is placed above, below when no room, never off screen; the text is inserted with textContent (never HTML); one bubble at a time; touch devices show it on long press is out of scope.
- FR-5 Tests: a Rust test per screen (Explorer page shell, Users, Models, Converters, Settings, Change logs, project page, file metadata) asserts the served HTML contains no ` title="` attribute inside a `<button`/`<a class="btn` and every icon only button has `data-tip`; the served `tips.js` contains `DELAY_MS = 1000`, a MutationObserver for `title`, and `textContent`; `explorer.js` emits `data-tip` not `title`. Existing tests asserting `title=` on buttons are updated, each argued.

## Out of scope
Touch/long press, rich tooltips with markup, changing the bubble design (it is the approved one).
