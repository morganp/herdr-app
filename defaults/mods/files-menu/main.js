// Right-click menu for the Files panel (and a terminal link's Open With, props.openWith): Open, Open With (native apps), Reveal, Copy path.
// A remote file opens through the remote-files mount (edits save back in place). Builds without it fall back to
// a copy in a local cache made with `hc exec --on <machine> cat`; that copy is not sent back.
import { View, div } from "gpui-kit";
import { v_flex, h_flex, InputState, Input, ScrollHandle } from "gpui-base";
import { props, closeOverlay, theme, exec, home, notify, window } from "herdr";

const q = s => `'${String(s).replace(/'/g, `'\\''`)}'`;

// A remote file as a local path through the remote-files mount: reads and writes go to the machine
// in place, and only the bytes an app touches cross the network. Null when this build has no remote-files.
async function mountedPath(on, path) {
  for (let i = 0; i < 8; i++) {
    let r;
    try { r = await exec("herdr-app", ["do", "remote.path", JSON.stringify({ machine: on, path })]); }
    catch { return null; }
    let out = null;
    try { out = JSON.parse(r.stdout); } catch {}
    if (out?.path) return out.path;
    if (out?.state !== "connecting") return null;
    await exec("sleep", ["1"]);
  }
  return null;
}

async function localCopy(p) {
  const base = `${home()}/Library/Caches/herdr-open/${p.on}`;
  const dir = `${base}${p.path.replace(/\/[^/]*$/, "")}`;
  const dest = `${dir}/${p.name}`;
  const r = await exec("sh", ["-c", `mkdir -p ${q(dir)} && "$HOME/.local/bin/hc" exec --on ${q(p.on)} --timeout 600 cat ${q(p.path)} > ${q(dest + ".part")} && mv ${q(dest + ".part")} ${q(dest)}`], { timeout: 600000 });
  if (r.code !== 0) throw new Error(r.stderr || "Download from remote failed");
  return dest;
}

async function openFile(p, app) {
  const mac = window()?.platform === "macos";
  try {
    const path = p.on ? (await mountedPath(p.on, p.path)) ?? (await localCopy(p)) : p.path;
    const r = mac ? await exec("open", app ? ["-a", app, path] : [path]) : await exec("xdg-open", [path]);
    if (r.code !== 0) throw new Error(r.stderr || "open failed");
  } catch (e) {
    notify({ title: "Cannot open file", body: String(e.message ?? e), level: "error" });
  }
}

async function apps() {
  const r = await exec("sh", ["-c", 'ls -1 /Applications /System/Applications "$HOME/Applications" 2>/dev/null | sed -n "s/\\.app$//p" | sort -fu']);
  return r.code === 0 ? r.stdout.split("\n").filter(Boolean) : [];
}

export default class FilesMenu extends View {
  init(_p, cx) {
    this.apps = null; this.with = false; this.busy = false; this.filter = ""; this.at = 0; this.scroll = ScrollHandle.new();
    this.input = InputState.new({ placeholder: "Search applications…" });
    this.input.on("change", (_e, cx) => { this.filter = this.input.value().toLowerCase(); this.at = 0; this.scroll.scroll_to_item(0); cx.notify(); });
    this.input.on("submit", (_e, cx) => { const a = this.matches()[this.at]; if (a) this.run(`app-${a}`, () => openFile(props(), a), cx); });
    this.handle = cx.focus_handle();
    // A link's "Open With…" in the terminal menu starts on the app list.
    if (props()?.openWith) { this.with = true; this.loadApps(cx); this.input.focus(); cx.timer.after(300, () => this.input.focus()); }
  }

  // Listed on the first Open With, not on every right-click.
  loadApps(cx) {
    if (this.loading) return;
    this.loading = true;
    cx.spawn(async cx => { this.apps = await apps().catch(() => []); cx.notify(); });
  }

  matches() { return (this.apps ?? []).filter(a => a.toLowerCase().includes(this.filter)); }

  run(_id, fn, cx) {
    if (this.busy) return;
    this.busy = true; cx.notify();
    // Keep the popup alive until done: closing it cancels this view's pending host calls.
    cx.spawn(async cx => { try { await fn(); } finally { closeOverlay(props().overlay); } });
  }

  item(id, label, t, fn, picked) {
    return h_flex().id(id).h(30).px(8).flex_none().items_center().rounded(7).text_color(t.foreground)
      .hover(s => s.bg(t.hover)).when(picked, el => el.bg(t.selected)).on_click((_e, cx) => this.run(id, fn, cx))
      .child(div().flex_1().truncate().child(label));
  }

  render(cx) {
    const p = props() ?? {}, t = theme(), mac = window()?.platform === "macos";
    const sep = () => div().mx(7).my(4).h(1).flex_none().bg(t.border);
    const root = v_flex().id("files-menu").w_full().min_h(0).p(5).bg(t.popover).text_size(12.8);
    if (this.busy) return root.child(div().p(10).text_color(t.dim).child(p.on ? `Fetching from ${p.on}…` : "Opening…"));
    if (this.with) {
      const list = this.matches();
      return root.track_focus(this.handle).on_key_down((e, cx) => {
          if (e.key === "down") this.at = Math.min(list.length - 1, this.at + 1);
          else if (e.key === "up") this.at = Math.max(0, this.at - 1);
          else if (e.key === "escape") return closeOverlay(p.overlay);
          else return;
          this.scroll.scroll_to_item(this.at);
          cx.notify();
        })
        .child(h_flex().id("fm-back").h(30).px(8).flex_none().items_center().rounded(7).text_color(t.muted).hover(s => s.bg(t.hover))
          .on_click((_e, cx) => { if (p.openWith) closeOverlay(p.overlay); else { this.with = false; cx.notify(); } }).child("← Open With"))
        .child(Input.new(this.input).h(30).px(8).flex_none().rounded(7).border_1().border_color(t.input).bg(t.background).text_color(t.foreground))
        .child(sep())
        .child(v_flex().id("fm-apps").flex_1().min_h(0).overflow_y_scrollbar().track_scroll(this.scroll)
          .children(list.map((a, i) => this.item(`app-${a}`, a, t, () => openFile(p, a), i === this.at)))
          .when(this.apps !== null && !list.length, el => el.child(div().p(8).text_color(t.dim).child(this.filter ? "No match" : "No applications found"))));
    }
    return root
      .when(!p.dir, el => el.child(this.item("fm-open", "Open", t, () => openFile(p, null)))
        .child(h_flex().id("fm-with").h(30).px(8).flex_none().items_center().rounded(7).text_color(t.foreground).hover(s => s.bg(t.hover))
          .on_click((_e, cx) => { this.with = true; this.loadApps(cx); this.input.focus(); cx.timer.after(300, () => this.input.focus()); cx.notify(); }).child(div().flex_1().child("Open With…")).child(div().text_color(t.dim).child("›")))
        .child(sep()))
      .when(p.dir && !p.on, el => el.child(this.item("fm-folder", mac ? "Open in Finder" : "Open folder", t, async () => { await exec(mac ? "open" : "xdg-open", [p.path]); })))
      .when(!p.on && !p.dir, el => el.child(this.item("fm-reveal", "Reveal in Finder", t, async () => { await exec("open", ["-R", p.path]); })))
      .child(this.item("fm-copy", "Copy path", t, async () => { await exec("sh", ["-c", `printf %s ${q(p.path)} | pbcopy`]); }));
  }
}
