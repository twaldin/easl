#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <QuartzCore/QuartzCore.h>
#import <WebKit/WebKit.h>
#import <stdbool.h>
#import <unistd.h>

@interface TileClip : NSView
@end
@implementation TileClip
- (BOOL)isFlipped { return YES; }
- (NSView *)hitTest:(NSPoint)p {
    NSView *hit = [super hitTest:p];
    return hit == self ? nil : hit;
}
@end

static NSView *parent;
static TileClip *board, *tile;
static WKWebView *web;
static NSString *stage;
static NSData *pixels;
static uint32_t width, height, serial;
static bool ready, pending, proxy;
static double started[5];
static const char *actions[] = {"count", "under", "focus", "text", "scroll"};

@interface Bridge : NSObject <WKScriptMessageHandler, WKNavigationDelegate>
@end
@implementation Bridge
- (void)userContentController:(WKUserContentController *)controller didReceiveScriptMessage:(WKScriptMessage *)message {
    NSDictionary *body = message.body;
    NSString *kind = body[@"kind"];
    if ([kind isEqualToString:@"ready"]) ready = true;
    for (unsigned a = 0; a < 5; a++) {
        if (started[a] && [kind isEqualToString:@(actions[a])]) {
            fprintf(stderr, "dom_ipc_ms stage=%s action=%s ms=%.3f\n", stage.UTF8String, actions[a], (CACurrentMediaTime() - started[a]) * 1000);
            started[a] = 0;
        }
    }
    NSData *json = [NSJSONSerialization dataWithJSONObject:body options:NSJSONWritingSortedKeys error:NULL];
    fprintf(stderr, "dom stage=%s %.*s\n", stage.UTF8String ?: "startup", (int)json.length, (const char *)json.bytes);
}
- (void)webViewWebContentProcessDidTerminate:(WKWebView *)view {
    fprintf(stderr, "webkit_error stage=%s content_process_terminated\n", stage.UTF8String ?: "startup");
}
@end

static Bridge *bridge;
static NSPoint from_top(NSView *view, double x, double y) {
    return NSMakePoint(x, view.isFlipped ? y : view.bounds.size.height - y);
}

void web_open(void *raw, const char *html) {
    parent = (__bridge NSView *)raw;
    bridge = [Bridge new];
    board = [TileClip new];
    board.wantsLayer = YES;
    board.layer.masksToBounds = YES;
    board.layer.cornerRadius = 30;
    tile = [TileClip new];
    tile.wantsLayer = YES;
    tile.layer.masksToBounds = YES;
    [parent addSubview:board];
    [board addSubview:tile];
    WKWebViewConfiguration *config = [WKWebViewConfiguration new];
    config.websiteDataStore = [WKWebsiteDataStore nonPersistentDataStore];
    [config.userContentController addScriptMessageHandler:bridge name:@"spike"];
    web = [[WKWebView alloc] initWithFrame:NSMakeRect(0, 0, 520, 360) configuration:config];
    web.navigationDelegate = bridge;
    [tile addSubview:web];
    [web loadHTMLString:@(html) baseURL:nil];
    fprintf(stderr, "gpui_raw_view window_id=%ld pid=%d scale=%.1f\n", (long)parent.window.windowNumber, getpid(), parent.window.backingScaleFactor);
}

bool web_ready(void) { return ready; }

static void js(NSString *source) {
    [web evaluateJavaScript:source completionHandler:^(__unused id value, NSError *error) {
        if (error) fprintf(stderr, "proxy_or_fixture_error stage=%s %s\n", stage.UTF8String, error.localizedDescription.UTF8String);
    }];
}

void web_place(bool snapshot, double x, double y, double scale, const char *label) {
    for (unsigned a = 0; a < 5; a++) {
        if (started[a]) fprintf(stderr, "no_dom_callback stage=%s action=%s\n", stage.UTF8String, actions[a]);
        started[a] = 0;
    }
    stage = @(label);
    proxy = snapshot;
    pixels = nil;
    NSPoint origin = from_top(parent, 32, 112);
    board.frame = NSMakeRect(origin.x, origin.y - (parent.isFlipped ? 0 : 410), 790, 410);
    tile.frame = snapshot ? NSMakeRect(1032, 0, 520, 360) : NSMakeRect(x - 32, y - 112, 520 * scale, 360 * scale);
    tile.bounds = NSMakeRect(0, 0, 520, 360);
    tile.layer.cornerRadius = 15;
    fprintf(stderr, "stage=%s x=%.1f y=%.1f scale=%.2f window_id=%ld child_flipped=%d visible=%d key=%d\n", label, x, y, scale, (long)parent.window.windowNumber, parent.isFlipped, parent.window.isVisible, parent.window.isKeyWindow);
    js([NSString stringWithFormat:@"document.activeElement.blur(); document.querySelector('input').value=''; scrollTo(0,0); sampleFrames('%s',12); null", label]);
}

void web_snapshot(void) {
    if (pending) { fprintf(stderr, "snapshot_busy stage=%s\n", stage.UTF8String); return; }
    pending = true;
    NSString *requested = stage;
    double start = CACurrentMediaTime();
    WKSnapshotConfiguration *config = [WKSnapshotConfiguration new];
    config.rect = web.bounds;
    config.snapshotWidth = @520;
    config.afterScreenUpdates = NO;
    [web takeSnapshotWithConfiguration:config completionHandler:^(NSImage *image, NSError *error) {
        double callback = CACurrentMediaTime();
        pending = false;
        if (error || !image) {
            fprintf(stderr, "snapshot_error stage=%s %s\n", requested.UTF8String, error.localizedDescription.UTF8String ?: "no image");
            return;
        }
        CGImageRef cg = [image CGImageForProposedRect:NULL context:nil hints:nil];
        if (!cg) { fprintf(stderr, "snapshot_error stage=%s no CGImage\n", requested.UTF8String); return; }
        size_t w = CGImageGetWidth(cg), h = CGImageGetHeight(cg);
        NSMutableData *data = [NSMutableData dataWithLength:w * h * 4];
        CGColorSpaceRef space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        CGContextRef bitmap = CGBitmapContextCreate(data.mutableBytes, w, h, 8, w * 4, space, kCGBitmapByteOrder32Little | kCGImageAlphaPremultipliedFirst);
        CGColorSpaceRelease(space);
        if (!bitmap) { fprintf(stderr, "snapshot_error stage=%s no bitmap context\n", requested.UTF8String); return; }
        CGContextDrawImage(bitmap, CGRectMake(0, 0, w, h), cg);
        CGContextRelease(bitmap);
        if (![stage isEqualToString:requested]) { fprintf(stderr, "snapshot_stale stage=%s\n", requested.UTF8String); return; }
        pixels = data;
        width = (uint32_t)w;
        height = (uint32_t)h;
        serial++;
        fprintf(stderr, "snapshot_callback stage=%s serial=%u request_ms=%.3f raster_ms=%.3f bytes=%zu size=%zux%zu\n", requested.UTF8String, serial, (callback - start) * 1000, (CACurrentMediaTime() - callback) * 1000, w * h * 4, w, h);
    }];
}

const uint8_t *web_pixels(uint32_t *w, uint32_t *h, uint32_t *id) {
    *w = width;
    *h = height;
    *id = serial;
    return pixels.bytes;
}

void web_proxy(uint32_t action, double x, double y) {
    if (action == 0) {
        fprintf(stderr, "proxy_hit stage=%s css_x=%.2f css_y=%.2f\n", stage.UTF8String, x, y);
        js([NSString stringWithFormat:@"{ const el = document.elementFromPoint(%f,%f); if (el instanceof HTMLInputElement) el.focus(); else el?.click(); } null", x, y]);
    } else if (action == 3) {
        js(@"if (document.activeElement instanceof HTMLInputElement) { document.activeElement.value += 'a'; document.activeElement.dispatchEvent(new InputEvent('input',{data:'a',bubbles:true})); } null");
    } else if (action == 4) {
        js([NSString stringWithFormat:@"scrollBy(0,%f); null", x]);
    }
}

static void drive(uint32_t action, double x, double y) {
    NSWindow *window = parent.window;
    NSPoint local = [parent convertPoint:from_top(parent, x, y) toView:nil];
    NSPoint superPoint = [parent convertPoint:from_top(parent, x, y) toView:parent.superview];
    NSView *hit = [parent hitTest:superPoint];
    fprintf(stderr, "dispatch stage=%s action=%s x=%.1f y=%.1f appkit_hit=%s\n", stage.UTF8String, actions[action], x, y, hit ? NSStringFromClass(hit.class).UTF8String : "none");
    if (action != 2 && !(proxy && action == 1)) {
        if (started[action]) fprintf(stderr, "no_dom_callback stage=%s action=%s\n", stage.UTF8String, actions[action]);
        started[action] = CACurrentMediaTime();
    }
    if (action == 3) {
        if (proxy) { web_proxy(action, 0, 0); return; }
        NSEvent *key = [NSEvent keyEventWithType:NSEventTypeKeyDown location:local modifierFlags:0 timestamp:NSProcessInfo.processInfo.systemUptime windowNumber:window.windowNumber context:nil characters:@"a" charactersIgnoringModifiers:@"a" isARepeat:NO keyCode:0];
        if (hit == web) [web keyDown:key];
    } else if (action == 4) {
        if (proxy) { web_proxy(action, 111, 0); return; }
        CGEventRef event = CGEventCreateScrollWheelEvent(NULL, kCGScrollEventUnitPixel, 1, -111);
        CGEventSetLocation(event, CGPointMake(local.x, local.y));
        if (hit == web) [web scrollWheel:[NSEvent eventWithCGEvent:event]];
        CFRelease(event);
    } else {
        for (NSEventType type = NSEventTypeLeftMouseDown; type <= NSEventTypeLeftMouseUp; type++) {
            NSEvent *mouse = [NSEvent mouseEventWithType:type location:local modifierFlags:0 timestamp:NSProcessInfo.processInfo.systemUptime windowNumber:window.windowNumber context:nil eventNumber:0 clickCount:1 pressure:type == NSEventTypeLeftMouseDown ? 1. : 0.];
            if (!proxy && hit == web) {
                if (type == NSEventTypeLeftMouseDown) [web mouseDown:mouse];
                else [web mouseUp:mouse];
            } else {
                [window sendEvent:mouse];
            }
        }
    }
}

void web_drive(uint32_t action, double x, double y) {
    dispatch_async(dispatch_get_main_queue(), ^{ drive(action, x, y); });
}

bool web_capture(const char *path) {
    const long own = parent.window.windowNumber;
    if (own <= 0) return false;
    NSTask *task = [NSTask new];
    task.executableURL = [NSURL fileURLWithPath:@"/usr/sbin/screencapture"];
    task.arguments = @[@"-x", @"-o", @"-l", @(own).stringValue, @(path)];
    NSError *error = nil;
    if (![task launchAndReturnError:&error]) {
        fprintf(stderr, "capture_error window_id=%ld %s\n", own, error.localizedDescription.UTF8String);
        return false;
    }
    [task waitUntilExit];
    fprintf(stderr, "capture stage=%s window_id=%ld exit=%d\n", stage.UTF8String, own, task.terminationStatus);
    for (unsigned a = 0; a < 5; a++) {
        if (started[a]) fprintf(stderr, "no_dom_callback stage=%s action=%s\n", stage.UTF8String, actions[a]);
        started[a] = 0;
    }
    if (task.terminationStatus == 0 && [[NSFileManager defaultManager] fileExistsAtPath:@(path)]) return true;

    NSString *png = @(path);
    NSDictionary *params = @{@"pid": @(getpid()), @"window_id": @(own),
        @"include_accessibility_tree": @NO, @"max_image_dimension": @0,
        @"screenshot_out_file": png, @"session": @"EaslNextMacWebSpike"};
    NSData *payload = [NSJSONSerialization dataWithJSONObject:params options:0 error:NULL];
    NSTask *fallback = [NSTask new];
    fallback.executableURL = [NSURL fileURLWithPath:@"/Applications/CuaDriver.app/Contents/MacOS/cua-driver"];
    fallback.arguments = @[@"call", @"get_window_state",
        [[NSString alloc] initWithData:payload encoding:NSUTF8StringEncoding]];
    NSString *response = [png stringByAppendingString:@".json"];
    [[NSFileManager defaultManager] createFileAtPath:response contents:nil attributes:nil];
    fallback.standardOutput = [NSFileHandle fileHandleForWritingAtPath:response];
    if (![fallback launchAndReturnError:&error]) {
        fprintf(stderr, "capture_error stage=%s window_id=%ld cua_driver=%s\n", stage.UTF8String, own, error.localizedDescription.UTF8String);
        return false;
    }
    [fallback waitUntilExit];
    fprintf(stderr, "capture stage=%s window_id=%ld cua_driver_exit=%d\n", stage.UTF8String, own, fallback.terminationStatus);
    return fallback.terminationStatus == 0 && [[NSFileManager defaultManager] fileExistsAtPath:png];
}

void web_memory(void) {
    NSTask *task = [NSTask new];
    task.executableURL = [NSURL fileURLWithPath:@"/bin/sh"];
    task.arguments = @[@"-c", [NSString stringWithFormat:@"/bin/ps -axo pid=,rss=,comm= | /usr/bin/awk '$1 == %d || $3 ~ /com[.]apple[.]WebKit[.](WebContent|Networking|GPU)$/ { print \"rss_kib stage=%s\", $0 }'", getpid(), stage.UTF8String]];
    task.standardOutput = NSFileHandle.fileHandleWithStandardError;
    NSError *error = nil;
    if ([task launchAndReturnError:&error]) [task waitUntilExit];
    else fprintf(stderr, "memory_error %s\n", error.localizedDescription.UTF8String);
}
