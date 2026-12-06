#import <Cocoa/Cocoa.h>

#include <cstdio>
#include <cstdlib>
#include <fcntl.h>
#include <unistd.h>

#include "include/cef_app.h"
#include "include/cef_application_mac.h"
#include "include/cef_client.h"
#include "include/cef_parser.h"
#include "include/wrapper/cef_library_loader.h"

@interface ProofApplication : NSApplication <CefAppProtocol>
@property(nonatomic, getter=isHandlingSendEvent) BOOL handlingSendEvent;
@end
@implementation ProofApplication
- (void)sendEvent:(NSEvent*)event {
  CefScopedSendingEvent scope;
  [super sendEvent:event];
}
@end

@interface ProofPanel : NSPanel
@end
@implementation ProofPanel
- (BOOL)canBecomeKeyWindow { return NO; }
- (BOOL)canBecomeMainWindow { return NO; }
@end

namespace {
constexpr int kWidth = 480;
constexpr int kHeight = 280;
constexpr char kFixture[] = R"(<!doctype html><meta charset=utf-8>
<meta http-equiv=Content-Security-Policy content="default-src 'none'; style-src 'unsafe-inline'">
<style>
body { margin:0; background:#19334d; color:white; font:32px system-ui; }
main { position:absolute; left:32px; top:32px; width:416px; height:216px;
  background:#2ac898; color:#19334d; display:grid; place-content:center; }
</style><main>CEF · CPU BGRA</main>)";

struct Scene {
  NSString* output;
  ProofPanel* panel;
  NSImageView* image;
  bool painted = false;
};

class Client final : public CefClient, public CefRenderHandler, public CefLifeSpanHandler {
 public:
  explicit Client(Scene& scene) : scene_(scene) {}
  CefRefPtr<CefRenderHandler> GetRenderHandler() override { return this; }
  CefRefPtr<CefLifeSpanHandler> GetLifeSpanHandler() override { return this; }
  void GetViewRect(CefRefPtr<CefBrowser>, CefRect& rect) override { rect = CefRect(0, 0, kWidth, kHeight); }
  void OnBeforeClose(CefRefPtr<CefBrowser>) override { CefQuitMessageLoop(); }

  void OnPaint(CefRefPtr<CefBrowser> browser, PaintElementType type, const RectList& dirty,
               const void* buffer, int width, int height) override {
    if (scene_.painted || type != PET_VIEW || width != kWidth || height != kHeight) return;
    auto pixels = static_cast<const UInt8*>(buffer);
    const UInt8* tile = pixels + 4 * (48 * width + 48);
    if (memcmp(pixels, "\x4d\x33\x19\xff", 4) || memcmp(tile, "\x98\xc8\x2a\xff", 4)) return;

    // CEF owns the buffer. The AppKit image outlives the paint callback.
    CFDataRef bytes = CFDataCreate(kCFAllocatorDefault, pixels, width * height * 4);
    CGDataProviderRef provider = CGDataProviderCreateWithCFData(bytes);
    CFRelease(bytes);
    CGColorSpaceRef srgb = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    CGImageRef cg = CGImageCreate(width, height, 8, 32, width * 4, srgb,
        kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little, provider,
        nullptr, false, kCGRenderingIntentDefault);
    CGColorSpaceRelease(srgb);
    CGDataProviderRelease(provider);
    NSBitmapImageRep* bitmap = [[NSBitmapImageRep alloc] initWithCGImage:cg];
    NSData* png = [bitmap representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
    if (![png writeToFile:[scene_.output stringByAppendingPathComponent:@"osr.png"] atomically:YES]) {
      fprintf(stderr, "osr_png_write_failed\n");
      CGImageRelease(cg);
      browser->GetHost()->CloseBrowser(true);
      return;
    }
    [scene_.image setImage:[[NSImage alloc] initWithCGImage:cg size:NSMakeSize(width, height)]];
    CGImageRelease(cg);
    [scene_.panel orderBack:nil];
    scene_.painted = true;
    fprintf(stderr, "cef_paint width=%d height=%d format=BGRA bytes=%d dirty=%zu tile=%02x%02x%02x%02x\n",
            width, height, width * height * 4, dirty.size(), tile[0], tile[1], tile[2], tile[3]);
    fprintf(stderr, "own_window pid=%d id=%ld visible=%d key=%d active=%d\n", getpid(),
            (long)scene_.panel.windowNumber, scene_.panel.isVisible, scene_.panel.isKeyWindow, NSApp.isActive);
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 12 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{
      browser->GetHost()->CloseBrowser(true);
    });
  }

 private:
  Scene& scene_;
  IMPLEMENT_REFCOUNTING(Client);
};

class App final : public CefApp, public CefBrowserProcessHandler {
 public:
  App(Scene& scene, const char* sentinel) : scene_(scene), sentinel_(sentinel) {}
  CefRefPtr<CefBrowserProcessHandler> GetBrowserProcessHandler() override { return this; }
  void OnBeforeCommandLineProcessing(const CefString& type, CefRefPtr<CefCommandLine> command) override {
    if (!type.empty()) return;
    command->AppendSwitch("disable-gpu");
    command->AppendSwitch("disable-background-networking");
    command->AppendSwitch("disable-component-update");
  }
  void OnBeforeChildProcessLaunch(CefRefPtr<CefCommandLine> command) override {
    if (command->GetSwitchValue("type") == "renderer") {
      command->AppendSwitchWithValue("cef-proof-sentinel", sentinel_);
    }
  }
  void OnContextInitialized() override {
    CefWindowInfo window;
    window.SetAsWindowless(nullptr);
    const std::string url = "data:text/html;base64," + CefBase64Encode(kFixture, sizeof(kFixture) - 1).ToString();
    if (!CefBrowserHost::CreateBrowserSync(window, new Client(scene_), url, CefBrowserSettings(), nullptr, nullptr)) {
      fprintf(stderr, "windowless_browser_create_failed\n");
      CefQuitMessageLoop();
    }
  }

 private:
  Scene& scene_;
  const char* sentinel_;
  IMPLEMENT_REFCOUNTING(App);
};
}  // namespace

int main(int argc, char* argv[]) {
  const char* guest = getenv("EASL_GUI_GUEST");
  const char* output = getenv("EASL_CEF_OUTPUT");
  const char* sentinel = getenv("EASL_CEF_SENTINEL");
  if (argc != 1 || !guest || strcmp(guest, "agent-gui") != 0 || !output || !sentinel) return 65;
  int fd = open(sentinel, O_RDONLY);
  fprintf(stderr, "browser_sentinel pid=%d euid=%u fd=%d\n", getpid(), geteuid(), fd);
  if (fd < 0) return 66;
  close(fd);

  CefScopedLibraryLoader loader;
  if (!loader.LoadInMain()) return 67;
  @autoreleasepool {
    [ProofApplication sharedApplication];
    if (![NSApp isKindOfClass:[ProofApplication class]]) return 68;
    NSRect rect = NSMakeRect(96, 96, kWidth, kHeight);
    ProofPanel* panel = [[ProofPanel alloc] initWithContentRect:rect
        styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskNonactivatingPanel
        backing:NSBackingStoreBuffered defer:NO];
    [panel setTitle:@"easl CEF packaging proof"];
    [panel setHidesOnDeactivate:NO];
    NSImageView* image = [[NSImageView alloc] initWithFrame:NSMakeRect(0, 0, kWidth, kHeight)];
    [panel setContentView:image];
    Scene scene{[NSString stringWithUTF8String:output], panel, image};

    CefSettings settings;
    settings.no_sandbox = false;
    settings.windowless_rendering_enabled = true;
    CefString(&settings.root_cache_path) = [[scene.output stringByAppendingPathComponent:@"cache"] fileSystemRepresentation];
    CefString(&settings.log_file) = [[scene.output stringByAppendingPathComponent:@"cef.log"] fileSystemRepresentation];
    CefRefPtr<App> app = new App(scene, sentinel);
    CefMainArgs args(argc, argv);
    if (!CefInitialize(args, settings, app, nullptr)) {
      int code = CefGetExitCode();
      fprintf(stderr, "cef_init_failed code=%d\n", code);
      return code ? code : 69;
    }
    fprintf(stderr, "cef_browser_initialized no_sandbox=%d osr=1\n", settings.no_sandbox);
    CefRunMessageLoop();
    CefShutdown();
    fprintf(stderr, "cef_shutdown painted=%d key=%d active=%d\n", scene.painted, panel.isKeyWindow, NSApp.isActive);
    return scene.painted ? 0 : 75;
  }
}
