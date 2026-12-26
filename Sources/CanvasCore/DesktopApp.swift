import Foundation

/// Easl Desktop (`clients/desktop`), the app that follows this one on macOS, Windows and Linux.
/// Board windows say it exists until that notice is closed or the app is installed.
public enum DesktopApp {
    public static let bundleID = "sh.easl.desktop"
    /// Always its newest release: GitHub's Latest is a `desktop-v*` release, never one of this app's.
    public static let download = URL(string: "https://github.com/twaldin/easl/releases/latest/download/easl-desktop-macos-arm64.zip")!

    public static func showsNotice(closed: Bool, installed: @autoclosure () -> Bool) -> Bool {
        !closed && !installed()
    }
}
