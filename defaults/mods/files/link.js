// Cmd-click a file path in a terminal on another machine: open it in its native app on this computer,
// through the remote-files mount (saves go back in place). Local terminals keep Herdr's usual opener.
import { exec, notify } from "herdr";
import { openNative } from "./native.js";

export async function handleLink({ link, source }) {
  const on = source?.machine;
  if (!on || link.kind !== "file") return "pass";
  let path = link.raw.replace(/^file:\/\/[^/]*/, "");
  try { path = decodeURIComponent(path); } catch {}
  path = path.replace(/:\d+(?::\d+)?$/, "").replace(/#L\d+.*$/, "");
  if (!path.startsWith("/") && !path.startsWith("~") && !source.cwd) return "pass";
  if (!path.startsWith("/") && !path.startsWith("~")) path = `${source.cwd.replace(/\/$/, "")}/${path.replace(/^\.\//, "")}`;
  // Only a regular file; say why when it cannot be opened. The shell on that machine expands ~.
  const script = 'p=$1; case "$p" in "~/"*) p="$HOME/${p#"~/"}";; esac; if [ -d "$p" ]; then echo dir; elif [ ! -e "$p" ]; then echo missing; elif [ ! -r "$p" ]; then echo denied; else printf "ok:%s" "$p"; fi';
  const r = await exec("sh", ["-c", script, "link", path], { on }).catch(() => null);
  if (!r || r.code !== 0) return "pass";
  const out = r.stdout.trim();
  if (out === "dir") return "pass";
  if (out === "missing" || out === "denied") {
    notify({ title: out === "denied" ? "Permission denied" : "File not found", body: `${on}:${path}`, level: "warning" });
    return "handled";
  }
  if (!out.startsWith("ok:")) return "pass";
  const real = out.slice(3);
  await openNative(real, real.split("/").pop(), on);
  return "handled";
}
