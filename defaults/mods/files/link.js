// Cmd-click a file path in a terminal on another machine: open it in its native app on this computer,
// through the remote-files mount (saves go back in place). Local terminals keep Herdr's usual opener.
import { exec } from "herdr";
import { openNative } from "./native.js";

export async function handleLink({ link, source }) {
  const on = source?.machine;
  if (!on || link.kind !== "file") return "pass";
  let path = link.raw.replace(/^file:\/\/[^/]*/, "");
  try { path = decodeURIComponent(path); } catch {}
  path = path.replace(/:\d+(?::\d+)?$/, "").replace(/#L\d+.*$/, "");
  if (!path.startsWith("/") && !path.startsWith("~") && !source.cwd) return "pass";
  if (!path.startsWith("/") && !path.startsWith("~")) path = `${source.cwd.replace(/\/$/, "")}/${path.replace(/^\.\//, "")}`;
  // Only a regular file that exists there; the shell on that machine expands ~.
  const script = 'p=$1; case "$p" in "~/"*) p="$HOME/${p#"~/"}";; esac; [ -f "$p" ] && printf %s "$p"';
  const r = await exec("sh", ["-c", script, "link", path], { on }).catch(() => null);
  if (!r || r.code !== 0 || !r.stdout) return "pass";
  await openNative(r.stdout, r.stdout.split("/").pop(), on);
  return "handled";
}
