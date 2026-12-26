import Foundation
import Testing
@testable import CanvasCore

/// The board windows' notice of Easl Desktop: there from the first launch, gone for good once
/// closed, and never on a Mac that has the app.
struct DesktopAppTests {
    let home = FileManager.default.temporaryDirectory.appendingPathComponent("desktop-app-\(UUID().uuidString)", isDirectory: true)
    var settings: UISettings.Store { .init(url: home.appendingPathComponent("ui-settings.json")) }

    /// A launch, which reads the settings afresh.
    func shows(installed: Bool = false) -> Bool {
        DesktopApp.showsNotice(closed: settings.load().desktopNoticeClosed, installed: installed)
    }

    @Test func theNoticeShowsUntilItIsClosed() throws {
        defer { try? FileManager.default.removeItem(at: home) }
        #expect(shows())
        // Settings from before the notice existed.
        try FileManager.default.createDirectory(at: home, withIntermediateDirectories: true)
        try Data(#"{"scale":1.3,"installUpdatesAutomatically":true}"#.utf8).write(to: settings.url)
        #expect(shows())
        try settings.update { $0.desktopNoticeClosed = true }
        #expect(!shows())
        #expect(settings.load() == UISettings(chromeTextScale: 1.3, installUpdatesAutomatically: true, desktopNoticeClosed: true))
        try settings.update { $0.chromeTextScale = 1.5 }
        #expect(!shows(), "another setting's write keeps it closed")
    }

    @Test func theNoticeStaysAwayWhereTheAppIsInstalled() throws {
        defer { try? FileManager.default.removeItem(at: home) }
        #expect(!shows(installed: true))
        #expect(shows(), "uninstalled again, never closed")
        try settings.update { $0.desktopNoticeClosed = true }
        #expect(!shows(installed: true))
    }
}
