// What a native app does to save a document: a temporary item on the same volume
// (`itemReplacementDirectory`), then NSFileManager.replaceItemAt, which is what NSDocument
// and FSReplaceObject use. Used by scripts/remote_fs_saves.py.
// Usage: remote_fs_replace <original> <new contents> [--no-temp-dir]
// With --no-temp-dir the new item is written next to the original instead.
import Foundation

let args = CommandLine.arguments
guard args.count >= 3 else {
    print("usage: remote_fs_replace <original> <new contents> [--no-temp-dir]")
    exit(2)
}
let fm = FileManager.default
let original = URL(fileURLWithPath: args[1])
do {
    let folder: URL
    if args.contains("--no-temp-dir") {
        folder = original.deletingLastPathComponent()
    } else {
        folder = try fm.url(for: .itemReplacementDirectory, in: .userDomainMask, appropriateFor: original, create: true)
    }
    let replacement = folder.appendingPathComponent("hrf-new-\(getpid()).tmp")
    try args[2].write(to: replacement, atomically: false, encoding: .utf8)
    let result = try fm.replaceItemAt(original, withItemAt: replacement)
    if !args.contains("--no-temp-dir") { try? fm.removeItem(at: folder) }
    print("ok -> \(result?.lastPathComponent ?? "nil") temp dir \(folder.path)")
} catch {
    let e = error as NSError
    print("error \(e.domain) \(e.code): \(e.localizedDescription) \(e.userInfo[NSUnderlyingErrorKey] ?? "")")
    exit(1)
}
