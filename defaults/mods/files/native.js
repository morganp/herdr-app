// Opening files in their native app, shared by the Files panel and the terminal link handler.
import { exec, home, notify, window } from "herdr";

const sq = x => `'${String(x).replace(/'/g, `'\\''`)}'`;
// A remote file as a local path through the remote-files mount: reads and writes go to the machine
// in place, and only the bytes an app touches cross the network. Null when this build has no remote-files.
export async function mountedPath(on, path) {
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

// A remote file opens through the mount; builds without remote-files fall back to a local copy made with `hc exec cat`.
export async function openNative(path, name, on) {
  try {
    let local = path;
    const mounted = on ? await mountedPath(on, path) : null;
    if (mounted) local = mounted;
    else if (on) {
      const dir = `${home()}/Library/Caches/herdr-open/${on}${path.replace(/\/[^/]*$/, "")}`;
      local = `${dir}/${name}`;
      const r = await exec("sh", ["-c", `mkdir -p ${sq(dir)} && "$HOME/.local/bin/hc" exec --on ${sq(on)} --timeout 600 cat ${sq(path)} > ${sq(local + ".part")} && mv ${sq(local + ".part")} ${sq(local)}`], { timeout: 600000 });
      if (r.code !== 0) throw new Error(r.stderr || "Download from remote failed");
    }
    const r = await exec(window()?.platform === "macos" ? "open" : "xdg-open", [local]);
    if (r.code !== 0) throw new Error(r.stderr || "open failed");
  } catch (e) { notify({ title: "Cannot open file", body: String(e.message ?? e), level: "error" }); }
}

// Formats that are not text: the panel opens these natively instead of trying a text preview.
const BINARY = new Set("pdf png jpg jpeg gif webp heic tif tiff bmp ico icns psd ai eps svgz mp3 m4a wav flac aac ogg mp4 m4v mov mkv avi webm zip gz tgz bz2 xz 7z rar tar dmg iso pkg doc docx xls xlsx ppt pptx pages numbers key odt ods odp epub mobi ttf otf woff woff2 sqlite db exe dll so dylib o a class jar wasm bin dat".split(" "));
export const isBinaryName = name => BINARY.has((name.includes(".") ? name.split(".").pop() : "").toLowerCase());
