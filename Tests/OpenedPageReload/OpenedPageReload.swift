import AppKit
import CanvasCore

@testable import CanvasApp

/// A page tile a link or file opens again (`CanvasView.showOpenedLink`, what `view.open_file` and
/// the `open` shim end in) reloads when its file changed since it loaded, and only then.
@MainActor
private enum OpenedPageReload {
    private static var failures = 0

    private static func require(_ value: Bool, _ message: String) {
        if !value {
            FileHandle.standardError.write(Data("FAIL \(message)\n".utf8))
            failures += 1
        }
    }

    /// The page's title and the marker the test left in it, which a reload clears.
    private static func page(_ browser: BrowserTile) async -> (title: String?, marked: Bool)? {
        guard let reply = try? await browser.perform(.eval(script: "({title: document.title, marked: window.openedPageMark === 1})"), driver: nil)
        else { return nil }
        return (reply["value"]?["title"]?.string, reply["value"]?["marked"]?.bool == true)
    }

    /// Opens `file` the way `view.open_file` does and shows the tile, as the app's router callback does.
    private static func open(_ file: URL, on board: Board, in canvas: CanvasView) -> (id: ObjectID, existing: Bool)? {
        guard case let .page(id, _, existing) = board.openReference(path: file.path, lines: nil, beside: nil) else { return nil }
        canvas.showOpenedLink(id, openedFrom: nil)
        return (id, existing)
    }

    static func main() async throws {
        guard let home = ProcessInfo.processInfo.environment["EASL_HOME"] else { fatalError("run.py must supply a disposable home") }
        let app = NSApplication.shared
        _ = app.setActivationPolicy(.accessory)
        app.finishLaunching()
        let root = URL(fileURLWithPath: home).appendingPathComponent("board")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        let file = root.appendingPathComponent("report.html")
        try "<!doctype html><title>one</title>".write(to: file, atomically: true, encoding: .utf8)
        let board = Board(id: "opened-page-reload", root: root)
        let canvas = CanvasView(board: board, viewport: nil, remote: nil)
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 650),
                              styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        canvas.frame = window.contentView!.bounds
        window.contentView!.addSubview(canvas)
        board.onEvent = { canvas.apply($0) }
        window.orderFront(nil)
        defer {
            board.onEvent = nil
            canvas.discard()
            window.close()
        }

        guard let first = open(file, on: board, in: canvas), !first.existing,
              let browser = canvas.tiles[first.id]?.content as? BrowserTile else { fatalError("the file must open in a new browser tile") }
        _ = try await browser.perform(.wait(.loadState(.complete), timeoutMs: 5000), driver: nil)
        _ = try await browser.perform(.eval(script: "window.openedPageMark = 1"), driver: nil)
        let loaded = await page(browser)
        print("case=loaded page=\(String(describing: loaded))")
        require(loaded?.title == "one" && loaded?.marked == true, "the page loaded and holds the marker")

        let unchanged = open(file, on: board, in: canvas)
        require(unchanged?.id == first.id && unchanged?.existing == true, "opening the file again reuses its tile")
        try await Task.sleep(for: .milliseconds(800))
        let kept = await page(browser)
        print("case=unchanged page=\(String(describing: kept))")
        require(kept?.title == "one" && kept?.marked == true, "an unchanged file doesn't reload the page")

        try "<!doctype html><title>two</title>".write(to: file, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.modificationDate: Date().addingTimeInterval(5)], ofItemAtPath: file.path)
        let changed = open(file, on: board, in: canvas)
        require(changed?.id == first.id && changed?.existing == true, "opening the changed file reuses its tile")
        var reloaded: (title: String?, marked: Bool)?
        let deadline = ContinuousClock.now + .seconds(5)
        while ContinuousClock.now < deadline {
            reloaded = await page(browser)
            if reloaded?.title == "two" { break }
            try await Task.sleep(for: .milliseconds(100))
        }
        print("case=changed page=\(String(describing: reloaded))")
        require(reloaded?.title == "two" && reloaded?.marked == false, "a changed file reloads the page")

        if failures != 0 { exit(1) }
        print("PASS a page opened again reloads only when its file changed")
    }
}

@MainActor
@_cdecl("EaslOpenedPageReloadMain")
func easlOpenedPageReloadMain(_ argc: Int32, _ argv: UnsafeMutablePointer<UnsafeMutablePointer<CChar>?>) -> Int32 {
    let app = NSApplication.shared
    Task { @MainActor in
        do {
            try await OpenedPageReload.main()
            app.terminate(nil)
        } catch {
            FileHandle.standardError.write(Data("FAIL \(error)\n".utf8))
            exit(1)
        }
    }
    app.run()
    return 0
}
