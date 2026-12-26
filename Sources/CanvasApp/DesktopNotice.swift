import AppKit
import CanvasCore

/// The strip under a board window's titlebar that says Easl Desktop exists (`DesktopApp`). It is
/// a titlebar accessory: it covers none of the board, and `view.snapshot`, which draws the
/// window's content, never has it.
@MainActor
final class DesktopNotice: NSTitlebarAccessoryViewController {
    private static let height: CGFloat = 28
    private static var closed = false
    private static var isShown = false

    /// Where Easl Desktop is on this Mac, as LaunchServices knows it.
    static var installed: URL? { NSWorkspace.shared.urlForApplication(withBundleIdentifier: DesktopApp.bundleID) }

    /// `closed`: the notice was closed on this Mac before (`UISettings.desktopNoticeClosed`).
    static func start(closed: Bool) {
        self.closed = closed
        refresh()
        // The user may come back from installing the app.
        NotificationCenter.default.addObserver(forName: NSApplication.didBecomeActiveNotification, object: nil, queue: .main) { _ in
            MainActor.assumeIsolated { refresh() }
        }
    }

    private static func refresh() {
        isShown = DesktopApp.showsNotice(closed: closed, installed: installed != nil)
        for case let window as CanvasWindow in NSApp.windows { place(in: window) }
    }

    static func place(in window: NSWindow) {
        let notice = window.titlebarAccessoryViewControllers.first { $0 is DesktopNotice }
        if !isShown {
            notice?.removeFromParent()
        } else if notice == nil {
            window.addTitlebarAccessoryViewController(DesktopNotice())
        }
    }

    /// Opens Easl Desktop, or its download in the browser while it isn't installed.
    static func openApp() {
        ExternalOpen.open(installed ?? DesktopApp.download, because: "Easl Desktop")
    }

    private init() {
        super.init(nibName: nil, bundle: nil)
        layoutAttribute = .bottom
        fullScreenMinHeight = Self.height

        let text = NSTextField(labelWithString: "New Easl Desktop for macOS, Windows and Linux")
        text.font = .systemFont(ofSize: 12)
        let download = NSButton(title: "Download", target: self, action: #selector(downloadClicked))
        download.bezelStyle = .push
        download.controlSize = .small
        download.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        download.setAccessibilityLabel("Download Easl Desktop")
        let symbol = NSImage(systemSymbolName: "xmark", accessibilityDescription: nil)?
            .withSymbolConfiguration(.init(pointSize: 10, weight: .semibold))
        let close = NSButton(image: symbol ?? NSImage(), target: self, action: #selector(closeClicked))
        close.bezelStyle = .accessoryBarAction
        close.showsBorderOnlyWhileMouseInside = true
        close.contentTintColor = .secondaryLabelColor
        close.toolTip = "Close"
        close.setAccessibilityLabel("Close Easl Desktop Notice")
        // The keyboard stays with the board, also after a click; its way here is the easl menu.
        for button in [download, close] { button.refusesFirstResponder = true }

        let row = NSStackView(views: [text, download])
        row.spacing = 10
        view = NSView(frame: NSRect(x: 0, y: 0, width: 440, height: Self.height))
        for part in [row, close] {
            part.translatesAutoresizingMaskIntoConstraints = false
            view.addSubview(part)
            part.centerYAnchor.constraint(equalTo: view.centerYAnchor).isActive = true
        }
        // It always fits: the empty board's hint, hidden or not, keeps a board window over 900 points wide.
        NSLayoutConstraint.activate([
            row.centerXAnchor.constraint(equalTo: view.centerXAnchor),
            close.trailingAnchor.constraint(equalTo: view.trailingAnchor, constant: -8),
        ])
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    @objc private func downloadClicked() { Self.openApp() }

    @objc private func closeClicked() {
        Self.closed = true
        Self.refresh()
        do {
            try ClientFiles.sync { try UISettings.Store(url: AppPaths.uiSettings).update { $0.desktopNoticeClosed = true } }
        } catch {
            CanvasWindowController.frontmost?.canvas.showNotice("Could not save that the notice is closed: \(error.localizedDescription)")
        }
    }
}
