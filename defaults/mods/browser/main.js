// A web page as a pane: { "mod": "browser", "props": { "url": "https://..." } }.
// Builds with the browser feature (macOS) draw the web view in this pane's
// place; this render only shows in builds without it.

import { View, div } from "gpui-kit";
import { v_flex } from "gpui-base";
import { props, theme } from "herdr";

export default class Browser extends View {
  render(cx) {
    const t = theme();
    const url = props()?.url ?? "";
    return v_flex()
      .size_full()
      .items_center()
      .justify_center()
      .gap(6)
      .p(18)
      .bg(t.background)
      .text_size(13)
      .child(div().text_color(t.foreground).child("Browser panes need a build with the browser feature"))
      .child(div().text_size(11).text_color(t.muted).child(url));
  }
}
