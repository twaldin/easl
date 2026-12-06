#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <Metal/Metal.h>
#import <QuartzCore/QuartzCore.h>
#import <math.h>
#import <stdbool.h>
#import <unistd.h>

typedef struct { float x, y, w, h; } SceneRect;

static __weak NSView *own_view;
static NSInteger own_number;
static bool focus_violation;
static id active_observer, key_observer;

void scene_watch(void) {
    NSNotificationCenter *center = NSNotificationCenter.defaultCenter;
    active_observer = [center addObserverForName:NSApplicationWillBecomeActiveNotification
        object:nil queue:nil usingBlock:^(NSNotification *note) {
            if (note.object != NSApp) return;
            focus_violation = true;
            fprintf(stderr, "GPUI_FOCUS_VIOLATION notification=app_will_become_active\n");
        }];
    key_observer = [center addObserverForName:NSWindowDidBecomeKeyNotification
        object:nil queue:nil usingBlock:^(NSNotification *note) {
            if (own_number != 0 && note.object != own_view.window) return;
            focus_violation = true;
            fprintf(stderr, "GPUI_FOCUS_VIOLATION notification=window_did_become_key\n");
        }];
}

bool scene_guard(void) {
    if (NSApp.isActive || own_view.window.isKeyWindow) {
        if (!focus_violation) {
            fprintf(stderr, "GPUI_FOCUS_VIOLATION active=%d key=%d\n",
                NSApp.isActive, own_view.window.isKeyWindow);
        }
        focus_violation = true;
    }
    return !focus_violation;
}

bool scene_unwatch(void) {
    bool ok = scene_guard();
    NSNotificationCenter *center = NSNotificationCenter.defaultCenter;
    [center removeObserver:active_observer];
    [center removeObserver:key_observer];
    active_observer = key_observer = nil;
    fprintf(stderr, "GPUI_FOCUS_FINAL active=%d key=%d latched_violation=%d\n",
        NSApp.isActive, own_view.window.isKeyWindow, !ok);
    return ok;
}

static CGRect clip_rect(CALayer *layer, SceneRect rect) {
    CGFloat y = layer.geometryFlipped ? rect.y : layer.bounds.size.height - rect.y - rect.h;
    return CGRectMake(rect.x, y, rect.w, rect.h);
}

uint32_t scene_attach(void *raw, SceneRect header, SceneRect board, SceneRect footer,
                      float radius) {
    NSView *view = (__bridge NSView *)raw;
    own_view = view;
    NSWindow *window = view.window;
    own_number = window.windowNumber;
    if (own_number <= 0 || own_number > UINT32_MAX || !scene_guard()) return 0;
    if (view.bounds.size.width < board.x + board.w ||
        view.bounds.size.height < footer.y + footer.h) {
        fprintf(stderr, "GPUI_UNEXPECTED_VIEW_SIZE width=%g height=%g\n",
            view.bounds.size.width, view.bounds.size.height);
        return 0;
    }
    CALayer *layer = view.layer;
    if (![layer isKindOfClass:CAMetalLayer.class] || ((CAMetalLayer *)layer).device == nil) {
        fprintf(stderr, "GPUI_NO_METAL_DEVICE layer=%s\n", NSStringFromClass(layer.class).UTF8String);
        return 0;
    }
    id<MTLDevice> device = ((CAMetalLayer *)layer).device;
    CAShapeLayer *mask = [CAShapeLayer layer];
    CGMutablePathRef path = CGPathCreateMutable();
    CGPathAddRoundedRect(path, NULL, clip_rect(layer, header), 10, 10);
    CGPathAddRoundedRect(path, NULL, clip_rect(layer, board), radius, radius);
    CGPathAddRoundedRect(path, NULL, clip_rect(layer, footer), 10, 10);
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    mask.frame = layer.bounds;
    mask.path = path;
    mask.contentsScale = layer.contentsScale;
    layer.mask = mask;
    [CATransaction commit];
    CGPathRelease(path);
    window.title = @"Easl Mac Sandbox Scene";
    fprintf(stderr, "GPUI_METAL pid=%d window_id=%ld layer=CAMetalLayer device=%s registry_id=%llu clip=layer-mask view_points=%gx%g active=%d key=%d visible=%d occlusion_visible=%d\n",
        getpid(), (long)own_number, device.name.UTF8String, (unsigned long long)device.registryID,
        view.bounds.size.width, view.bounds.size.height, NSApp.isActive, window.isKeyWindow,
        window.isVisible, !!(window.occlusionState & NSWindowOcclusionStateVisible));
    return (uint32_t)own_number;
}

bool scene_owner(uint32_t number) {
    if (number != own_number || own_view.window.windowNumber != number || !scene_guard()) return false;
    CFArrayRef info = CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow, number);
    NSArray *windows = CFBridgingRelease(info);
    NSDictionary *item = windows.firstObject;
    return windows.count == 1 && [item[(__bridge NSString *)kCGWindowOwnerPID] intValue] == getpid()
        && [item[(__bridge NSString *)kCGWindowNumber] unsignedIntValue] == number;
}

void scene_redraw(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        if (scene_guard()) own_view.needsDisplay = YES;
    });
}

static NSEvent *wheel_event(NSPoint local, int32_t delta) {
    CGEventRef cg = CGEventCreateScrollWheelEvent(NULL, kCGScrollEventUnitPixel, 1, delta);
    if (!cg) return nil;
    // An unposted Quartz event may expose either screen-coordinate Y convention in AppKit.
    // Check the exact coordinates read by GPUI before handing the event to the view.
    const CGPoint base = CGPointMake(local.x, local.y);
    CGEventSetLocation(cg, base);
    NSPoint origin = [NSEvent eventWithCGEvent:cg].locationInWindow;
    NSEvent *result = nil;
    for (int dy = -1; dy <= 1; dy += 2) {
        CGEventSetLocation(cg, CGPointMake(base.x + local.x - origin.x,
                                          base.y + dy * (local.y - origin.y)));
        NSEvent *event = [NSEvent eventWithCGEvent:cg];
        NSPoint actual = event.locationInWindow;
        if (event.type == NSEventTypeScrollWheel && fabs(actual.x - local.x) < 0.25 &&
            fabs(actual.y - local.y) < 0.25 && event.scrollingDeltaY != 0) {
            result = event;
            break;
        }
    }
    CFRelease(cg);
    return result;
}

void scene_drive(uint32_t kind, double x, double y, int32_t value, uint16_t keycode) {
    dispatch_async(dispatch_get_main_queue(), ^{
        NSView *view = own_view;
        NSWindow *window = view.window;
        if (!window || window.windowNumber != own_number || !scene_guard()) return;
        double time = NSProcessInfo.processInfo.systemUptime;
        NSPoint local = NSMakePoint(x, window.contentView.frame.size.height - y);
        if (kind == 0) {
            NSPoint point = [view.superview convertPoint:local fromView:nil];
            if ([view hitTest:point] != view) {
                fprintf(stderr, "APPKIT_INPUT_BLOCKED kind=click x=%g y=%g reason=own_view_hit_test\n", x, y);
                return;
            }
            for (unsigned up = 0; up < 2; ++up) {
                NSEvent *event = [NSEvent mouseEventWithType:up ? NSEventTypeLeftMouseUp : NSEventTypeLeftMouseDown
                    location:local modifierFlags:0 timestamp:time windowNumber:own_number context:nil
                    eventNumber:0 clickCount:1 pressure:up ? 0 : 1];
                if (up) [view mouseUp:event];
                else [view mouseDown:event];
            }
        } else if (kind == 1) {
            unichar letter = (unichar)value;
            NSString *text = [NSString stringWithCharacters:&letter length:1];
            NSEvent *event = [NSEvent keyEventWithType:NSEventTypeKeyDown location:NSZeroPoint
                modifierFlags:0 timestamp:time windowNumber:own_number context:nil characters:text
                charactersIgnoringModifiers:text isARepeat:NO keyCode:keycode];
            [view keyDown:event];
        } else {
            NSEvent *event = wheel_event(local, value);
            if (!event) {
                fprintf(stderr, "APPKIT_INPUT_BLOCKED kind=wheel x=%g y=%g reason=event_coordinates\n", x, y);
                return;
            }
            [view scrollWheel:event];
        }
        scene_guard();
    });
}

void scene_stop(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        // terminate: exits inside AppKit, before Rust can reap the broker.
        [NSApp stop:nil];
        NSEvent *wake = [NSEvent otherEventWithType:NSEventTypeApplicationDefined location:NSZeroPoint
            modifierFlags:0 timestamp:0 windowNumber:0 context:nil subtype:0 data1:0 data2:0];
        [NSApp postEvent:wake atStart:YES];
    });
}
