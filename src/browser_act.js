// browser.click and browser.type, run inside the page by `BrowserView::act`.
// Called as (function)(args) and answers a JSON string: {element, ...} or {error}.
// Searches the page, its open shadow roots and its same-origin frames (cookie banners and
// sign-in forms often sit in one). A cross-origin frame cannot be reached from here.
function (a) {
  const fail = (error) => JSON.stringify({ error });
  const scopes = [], blocked = [];
  const collect = (root) => {
    scopes.push(root);
    for (const el of root.querySelectorAll('*')) {
      if (el.shadowRoot) collect(el.shadowRoot);
      if (el.tagName === 'IFRAME' || el.tagName === 'FRAME') {
        let inner = null;
        try { inner = el.contentDocument; } catch (e) {}
        if (inner && inner.documentElement) collect(inner); else blocked.push(el.src || el.name || 'frame');
      }
    }
  };
  collect(document);
  const all = (selector) => scopes.flatMap((root) => Array.from(root.querySelectorAll(selector)));
  const first = (selector) => { for (const root of scopes) { const el = root.querySelector(selector); if (el) return el; } return null; };
  const notFound = (what) => {
    const extra = (scopes.length > 1 ? ' (searched ' + (scopes.length - 1) + ' shadow roots and frames)' : '')
      + (blocked.length ? ' (' + blocked.length + ' cross-origin frame(s) cannot be searched: ' + blocked.slice(0, 3).join(', ') + ')' : '');
    return fail(what + extra);
  };
  const deepActive = () => {
    let el = document.activeElement;
    for (let i = 0; el && i < 20; i++) {
      if (el.shadowRoot && el.shadowRoot.activeElement) el = el.shadowRoot.activeElement;
      else if ((el.tagName === 'IFRAME' || el.tagName === 'FRAME') && el.contentDocument && el.contentDocument.activeElement) el = el.contentDocument.activeElement;
      else break;
    }
    return el;
  };
  const clean = (s) => (s || '').replace(/\s+/g, ' ').trim();
  const visible = (el) => {
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0 && getComputedStyle(el).visibility !== 'hidden';
  };
  const label = (el) => clean(el.innerText) || clean(el.value) || clean(el.getAttribute('aria-label')) || clean(el.getAttribute('title')) || clean(el.getAttribute('placeholder'));
  const describe = (el) => {
    const out = { tag: el.tagName.toLowerCase() };
    if (el.id) out.id = el.id;
    const type = el.getAttribute('type');
    if (type) out.type = type;
    const text = label(el);
    if (text) out.text = text.length > 80 ? text.slice(0, 80) + '...' : text;
    return out;
  };
  const bySelector = (selector) => {
    try {
      return first(selector) || notFound('nothing on the page matches selector ' + JSON.stringify(selector));
    } catch (e) {
      return fail('not a CSS selector: ' + JSON.stringify(selector));
    }
  };

  if (a.act === 'click') {
    let el, matches = 1;
    if (a.selector != null) {
      el = bySelector(a.selector);
      if (typeof el === 'string') return el;
    } else {
      // Things made to be clicked first; then any element that holds exactly this text.
      const want = clean(a.text).toLowerCase();
      const clickable = 'a[href],button,input[type=button],input[type=submit],input[type=reset],input[type=checkbox],input[type=radio],summary,label,select,[role=button],[role=link],[role=tab],[role=menuitem],[role=option],[role=checkbox],[role=radio],[role=switch],[onclick],[tabindex]';
      const pool = all(clickable).filter(visible);
      let found = pool.filter((e) => label(e).toLowerCase() === want);
      if (!found.length) {
        // The innermost elements whose own text is the wanted text.
        found = all('*').filter((e) => visible(e) && clean(e.innerText).toLowerCase() === want);
        found = found.filter((e) => !found.some((other) => other !== e && e.contains(other)));
      }
      if (!found.length) found = pool.filter((e) => label(e).toLowerCase().includes(want));
      if (!found.length) return notFound('nothing clickable on the page shows the text ' + JSON.stringify(a.text));
      matches = found.length;
      el = found[0];
    }
    if (el.disabled) return fail('that element is disabled');
    el.scrollIntoView({ block: 'center', inline: 'center' });
    const r = el.getBoundingClientRect();
    const view = el.ownerDocument.defaultView || window;
    const at = { bubbles: true, cancelable: true, composed: true, view, clientX: r.left + r.width / 2, clientY: r.top + r.height / 2, button: 0 };
    // Menus and custom buttons often act on press, not on click: send the whole gesture.
    const press = { ...at, buttons: 1, detail: 1 };
    el.dispatchEvent(new PointerEvent('pointerdown', { ...press, pointerId: 1, pointerType: 'mouse', isPrimary: true }));
    const down = el.dispatchEvent(new MouseEvent('mousedown', press));
    if (down && typeof el.focus === 'function') el.focus({ preventScroll: true });
    el.dispatchEvent(new PointerEvent('pointerup', { ...at, pointerId: 1, pointerType: 'mouse', isPrimary: true }));
    el.dispatchEvent(new MouseEvent('mouseup', { ...at, detail: 1 }));
    el.click();
    return JSON.stringify({ element: describe(el), matches });
  }

  // type
  let el = deepActive();
  if (a.selector != null) {
    el = bySelector(a.selector);
    if (typeof el === 'string') return el;
  }
  const field = (e) => e && ((e.tagName === 'TEXTAREA' || (e.tagName === 'INPUT' && !/^(button|submit|reset|checkbox|radio|file|image|range|color|hidden)$/i.test(e.type))) ? 'value' : e.isContentEditable ? 'rich' : null);
  // A selector may name an editor's frame (a code editor's root): type in the field inside it.
  if (el && !field(el) && a.selector != null) {
    el = Array.from(el.querySelectorAll('textarea,input,[contenteditable]')).find(field) || el;
  }
  const kind = field(el);
  if (!kind) {
    return fail(a.selector != null ? 'that element does not take text' : 'no text field has the focus on the page: give selector, or browser.click the field first');
  }
  if (el.disabled || el.readOnly) return fail('that field is read-only');
  const doc = el.ownerDocument; // a framed field is edited through its own document
  el.focus();
  if (a.clear) {
    if (kind === 'value') el.select();
    else (doc.defaultView || window).getSelection().selectAllChildren(el);
    if (!a.text) doc.execCommand('delete');
  }
  if (a.text) {
    let ok = true;
    if (kind === 'value') {
      // insertText goes through the page's own input handling (frameworks hear it, undo works).
      ok = doc.execCommand('insertText', false, a.text);
      if (!ok) {
        // Fields that refuse editing commands (type=number, date...): set the value as the page's own code would see it.
        const proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
        const set = Object.getOwnPropertyDescriptor(proto, 'value').set;
        set.call(el, (a.clear ? '' : el.value) + a.text);
        el.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText', data: a.text }));
        el.dispatchEvent(new Event('change', { bubbles: true }));
        ok = true;
      }
    } else {
      a.text.split('\n').forEach((line, i) => {
        if (i) ok = doc.execCommand('insertParagraph') && ok;
        if (line) ok = doc.execCommand('insertText', false, line) && ok;
      });
    }
    if (!ok) return fail('the page refused the text');
  }
  if (a.submit) {
    const key = { bubbles: true, cancelable: true, composed: true, key: 'Enter', code: 'Enter', keyCode: 13, which: 13 };
    const go = el.dispatchEvent(new KeyboardEvent('keydown', key));
    if (go) el.dispatchEvent(new KeyboardEvent('keypress', key));
    el.dispatchEvent(new KeyboardEvent('keyup', key));
    // A made-up Enter does not submit by itself: do what a real one does in a form's field.
    if (go && el.tagName === 'INPUT' && el.form) el.form.requestSubmit();
  }
  return JSON.stringify({ element: describe(el), typed: Array.from(a.text || '').length });
}
