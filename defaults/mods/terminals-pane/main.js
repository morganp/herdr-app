// Terminals pane header; props: { pane, terminal }. A browser pane gets
// back, forward, reload (stop while loading) and its address.

import { View, div, svg, image } from "gpui-kit";
import { h_flex } from "gpui-base";
import { panes, props, run, home } from "herdr";


function folder(cwd) {
  if (!cwd) return "";
  const h = home();
  return cwd === h ? "~" : cwd.startsWith(h + "/") ? "~" + cwd.slice(h.length) : cwd;
}

export default class TerminalsPane extends View {
  me() {
    return panes().find((p) => p.pane === props()?.pane);
  }

  button(id, icon, command, args) {
    return div()
      .id(id)
      .p(4)
      .rounded(5)
      .text_color("#5d6168")
      .cursor_pointer()
      .hover((s) => s.bg("#ffffff0d").text_color("#d6d8db"))
      .on_click((_e, cx) => {
        cx.stop_propagation();
        run(command, args);
      })
      .child(svg(`mods/pane/${icon}.svg`).size(15));
  }

  navButton(id, icon, enabled, command, pane) {
    return div()
      .id(id)
      .p(4)
      .rounded(5)
      .text_color("#5d6168")
      .when(!enabled, (el) => el.opacity(0.35))
      .when(enabled, (el) =>
        el
          .cursor_pointer()
          .hover((s) => s.bg("#ffffff0d").text_color("#d6d8db"))
          .on_click((_e, cx) => {
            cx.stop_propagation();
            run(command, { pane });
          }),
      )
      .child(svg(`mods/pane/${icon}.svg`).size(15));
  }

  browserHead(p) {
    const pane = p.pane;
    const b = p.browser ?? {};
    return h_flex()
      .id(`tm-head-${pane}`)
      .size_full()
      .pl(8)
      .pr(8)
      .gap(4)
      .items_center()
      .text_size(14)
      .on_click(() => run("pane.focus", { pane }))
      .child(this.navButton(`tb-back-${pane}`, "back", Boolean(b.can_go_back), "browser.back", pane))
      .child(this.navButton(`tb-fwd-${pane}`, "forward", Boolean(b.can_go_forward), "browser.forward", pane))
      .child(
        b.loading
          ? this.navButton(`tb-stop-${pane}`, "close", true, "browser.stop", pane)
          : this.navButton(`tb-reload-${pane}`, "reload", true, "browser.reload", pane),
      )
      .child(
        h_flex()
          .id(`tb-addr-${pane}`)
          .flex_1()
          .min_w(0)
          .h(26)
          .ml(4)
          .mr(4)
          .px(10)
          .gap(8)
          .items_center()
          .rounded(8)
          .bg("#ffffff0d")
          .cursor_pointer()
          .on_click((_e, cx) => {
            cx.stop_propagation();
            run("browser.navigate", { pane });
          })
          .child(div().flex_none().max_w(260).truncate().font_semibold().text_color(p.focused ? "#e8e9eb" : "#a9adb3").child(b.title || "Browser"))
          .child(div().flex_1().truncate().text_color("#8b8f95").child(b.url || "")),
      )
      .when(b.loading, (el) => el.child(svg("mods/workspace-chrome/spinner.svg").size(13).flex_none().text_color("#8b8f95").spin(900)))
      .child(this.button(`tb-r-${pane}`, "split-right", "pane.split", { direction: "right", pane }))
      .child(this.button(`tb-d-${pane}`, "split-down", "pane.split", { direction: "down", pane }))
      .child(this.button(`tb-z-${pane}`, p.zoomed ? "unzoom" : "zoom", "pane.zoom", { pane }))
      .child(this.button(`tb-x-${pane}`, "close", "pane.close", { pane }));
  }

  render() {
    const p = this.me();
    if (!p) return div();
    if (p.mod === "browser" && p.browser) return this.browserHead(p);
    const pane = p.pane;
    const g = p.program;
    const where = folder(p.cwd);
    // Shells often put the folder in their title already.
    const title = p.title || "shell";
    const dir = where && !title.includes(where) && !/^[~/]/.test(title) ? where : "";
    return h_flex()
      .id(`tm-head-${pane}`)
      .size_full()
      .pl(12)
      .pr(8)
      .gap(8)
      .items_center()
      .text_size(14)
      .on_click(() => run("pane.focus", { pane }))
      .when(Boolean(g?.icon), (el) =>
        el.child(g.tint ? svg(g.icon).size(16).flex_none().text_color("#d6d8db") : image(g.icon).w(15).h(15).flex_none()),
      )
      .child(div().flex_none().max_w(320).truncate().font_semibold().text_color(p.focused ? "#e8e9eb" : "#a9adb3").child(title))
      .child(div().flex_1().truncate().text_color("#8b8f95").child(dir))
      .child(this.button(`th-r-${pane}`, "split-right", "pane.split", { direction: "right", pane }))
      .child(this.button(`th-d-${pane}`, "split-down", "pane.split", { direction: "down", pane }))
      .child(this.button(`th-z-${pane}`, p.zoomed ? "unzoom" : "zoom", "pane.zoom", { pane }))
      .child(this.button(`th-x-${pane}`, "close", "pane.close", { pane }));
  }
}
