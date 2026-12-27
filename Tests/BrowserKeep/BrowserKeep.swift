import AppKit
import CanvasCore
import WebKit

@testable import CanvasApp

/// A page that the user typed into is there, as they left it, when they come back after more than
/// `BrowserTile.releaseDelay`: the last `BrowserTile.undonePages` of them. One that they only looked at
/// is released by then.
@MainActor
private enum BrowserKeep {
    private static var failures = 0

    private static func require(_ value: Bool, _ message: String) {
        if !value {
            FileHandle.standardError.write(Data("FAIL \(message)\n".utf8))
            failures += 1
        }
    }

    /// Not a browser command: those count as an agent's, which keeps any page for a while.
    private static func value(_ webView: WKWebView) async -> String? {
        try? await webView.evaluateJavaScript("document.querySelector('#name')?.value ?? null") as? String
    }

    static func main() async throws {
        guard let home = ProcessInfo.processInfo.environment["EASL_HOME"] else { fatalError("run.py must supply a disposable home") }
        let app = NSApplication.shared
        _ = app.setActivationPolicy(.accessory)
        app.finishLaunching()
        let root = URL(fileURLWithPath: home).appendingPathComponent("board")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        let file = root.appendingPathComponent("form.html")
        try "<!doctype html><title>Form</title><form><input id=name></form>".write(to: file, atomically: true, encoding: .utf8)
        let board = Board(id: "browser-keep", root: root)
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

        let tiles = (0..<BrowserTile.undonePages + 2).map { index in
            let object = board.create(type: .browser, props: .object(["url": .string(file.absoluteString)]),
                                      frame: Frame(x: Double(index) * 80, y: 0, w: 420, h: 400))
            guard let browser = canvas.tiles[object.id]?.content as? BrowserTile else { fatalError("the canvas must create a real browser tile") }
            return browser
        }
        let typed = tiles[0], older = tiles[1], looked = tiles[2]
        let pages = tiles.map { $0.ensureWebView() }
        let page = pages[0]
        for page in pages {
            let deadline = ContinuousClock.now + .seconds(20)
            while ContinuousClock.now < deadline, await value(page) != "" { try await Task.sleep(for: .milliseconds(50)) }
            _ = try await page.evaluateJavaScript("document.querySelector('#name').focus()")
        }
        func type(_ text: String, into page: WKWebView) async throws {
            window.makeFirstResponder(page)
            let before = await value(page) ?? ""
            (page as? NSTextInputClient)?.insertText(text, replacementRange: NSRange(location: NSNotFound, length: 0))
            let deadline = ContinuousClock.now + .seconds(5)
            while ContinuousClock.now < deadline, await value(page) == before { try await Task.sleep(for: .milliseconds(5)) }
        }
        // The first one again at once, so that the second is the one typed into the longest ago.
        let start = ContinuousClock.now
        try await type("half ", into: page)
        try await type("older", into: pages[1])
        try await type("a form", into: page)
        print("case=order took=\(ContinuousClock.now - start)")
        for page in pages[3...] { try await type("newer", into: page) }
        let before = await value(page)
        print("case=typed value=\(String(describing: before))")
        require(before == "half a form", "the page takes what is typed")

        for tile in tiles { tile.setLive(false) }
        try await Task.sleep(for: .seconds(BrowserTile.releaseDelay + 5))
        require(looked.webView == nil, "a page nobody typed into is released")
        require(typed.webView === page, "the page with the half-filled form stays")
        require(older.webView == nil, "only the pages typed into last stay")
        let after = await value(page)
        print("case=left value=\(String(describing: after))")
        require(after == "half a form", "the form is as the user left it")

        if failures != 0 { exit(1) }
        print("PASS a half-filled form outlives two minutes out of view")
    }
}

@MainActor
@_cdecl("EaslBrowserKeepMain")
func easlBrowserKeepMain(_ argc: Int32, _ argv: UnsafeMutablePointer<UnsafeMutablePointer<CChar>?>) -> Int32 {
    let app = NSApplication.shared
    Task { @MainActor in
        do {
            try await BrowserKeep.main()
            app.terminate(nil)
        } catch {
            FileHandle.standardError.write(Data("FAIL \(error)\n".utf8))
            exit(1)
        }
    }
    app.run()
    return 0
}
