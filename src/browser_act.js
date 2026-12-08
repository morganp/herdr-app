// browser.click and browser.type, run inside the page by `BrowserView::act`.
// Called as (function)(args) and answers a JSON string: {element, ...} or {error}.
// Top document only: frames and shadow roots are not searched.
function (a) {
  const fail = (error) => JSON.stringify({ error });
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
      return document.querySelector(selector) || fail('nothing on the page matches selector ' + JSON.stringify(selector));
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
      const pool = Array.from(document.querySelectorAll(clickable)).filter(visible);
      let found = pool.filter((e) => label(e).toLowerCase() === want);
      if (!found.length) {
        // The innermost elements whose own text is the wanted text.
        found = Array.from(document.querySelectorAll('body *')).filter((e) => visible(e) && clean(e.innerText).toLowerCase() === want);
        found = found.filter((e) => !found.some((other) => other !== e && e.contains(other)));
      }
      if (!found.length) found = pool.filter((e) => label(e).toLowerCase().includes(want));
      if (!found.length) return fail('nothing clickable on the page shows the text ' + JSON.stringify(a.text));
      matches = found.length;
      el = found[0];
    }
    if (el.disabled) return fail('that element is disabled');
    el.scrollIntoView({ block: 'center', inline: 'center' });
    const r = el.getBoundingClientRect();
    const at = { bubbles: true, cancelable: true, composed: true, view: window, clientX: r.left + r.width / 2, clientY: r.top + r.height / 2, button: 0 };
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
  let el = document.activeElement;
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
  el.focus();
  if (a.clear) {
    if (kind === 'value') el.select();
    else getSelection().selectAllChildren(el);
    if (!a.text) document.execCommand('delete');
  }
  if (a.text) {
    let ok = true;
    if (kind === 'value') {
      // insertText goes through the page's own input handling (frameworks hear it, undo works).
      ok = document.execCommand('insertText', false, a.text);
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
        if (i) ok = document.execCommand('insertParagraph') && ok;
        if (line) ok = document.execCommand('insertText', false, line) && ok;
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
