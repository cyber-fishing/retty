// Native AppKit/CoreGraphics driver for scripts/test-macos.py.
// It has no accessibility prompt and never targets another application's PID.
#import <Cocoa/Cocoa.h>
#import <ApplicationServices/ApplicationServices.h>
#import <dlfcn.h>
#import <math.h>

static void fail(NSString *message) {
    fprintf(stderr, "%s\n", message.UTF8String);
    exit(2);
}

static void emit(id value) {
    NSData *data = [NSJSONSerialization dataWithJSONObject:value options:0 error:NULL];
    if (data == nil) fail(@"Could not encode native result");
    fwrite(data.bytes, 1, data.length, stdout);
    fputc('\n', stdout);
}

static BOOL post_access(void) {
    typedef BOOL (*Preflight)(void);
    Preflight preflight = (Preflight)dlsym(RTLD_DEFAULT, "CGPreflightPostEventAccess");
    return preflight == NULL || preflight();
}

static void permissions(void) {
    emit(@{@"accessibility": @(AXIsProcessTrusted()), @"post_events": @(post_access())});
}

static void activate_pid(pid_t pid) {
    NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
    if (app == nil || app.terminated) fail(@"Test application is not running");
    [app activateWithOptions:NSApplicationActivateAllWindows | NSApplicationActivateIgnoringOtherApps];
    usleep(80000);
}

static CFTypeRef copy_attribute(AXUIElementRef element, CFStringRef name) {
    CFTypeRef value = NULL;
    if (AXUIElementCopyAttributeValue(element, name, &value) != kAXErrorSuccess) return NULL;
    return value;
}

static CGRect element_rect(AXUIElementRef element) {
    CFTypeRef position = copy_attribute(element, kAXPositionAttribute);
    CFTypeRef size = copy_attribute(element, kAXSizeAttribute);
    CGPoint origin = CGPointZero;
    CGSize dimensions = CGSizeZero;
    BOOL valid = position != NULL && size != NULL &&
        AXValueGetType((AXValueRef)position) == kAXValueTypeCGPoint &&
        AXValueGetType((AXValueRef)size) == kAXValueTypeCGSize &&
        AXValueGetValue((AXValueRef)position, kAXValueTypeCGPoint, &origin) &&
        AXValueGetValue((AXValueRef)size, kAXValueTypeCGSize, &dimensions);
    if (position != NULL) CFRelease(position);
    if (size != NULL) CFRelease(size);
    return valid ? CGRectMake(origin.x, origin.y, dimensions.width, dimensions.height) : CGRectNull;
}

static NSDictionary *rect_json(CGRect rect) {
    return @{@"x": @(rect.origin.x), @"y": @(rect.origin.y),
             @"width": @(rect.size.width), @"height": @(rect.size.height)};
}

static NSString *element_identifier(AXUIElementRef element) {
    CFTypeRef value = copy_attribute(element, CFSTR("AXIdentifier"));
    if (value == NULL) value = copy_attribute(element, CFSTR("AXDOMIdentifier"));
    if (value == NULL) return nil;
    NSString *result = CFGetTypeID(value) == CFStringGetTypeID() ?
        [NSString stringWithString:(__bridge NSString *)value] : nil;
    CFRelease(value);
    return result;
}

static BOOL wanted_identifier(NSString *identifier) {
    if ([identifier isEqualToString:@"pane-primary"] ||
        [identifier isEqualToString:@"pane-secondary"] ||
        [identifier isEqualToString:@"add-pick"] ||
        [identifier isEqualToString:@"paste-confirm"] ||
        [identifier isEqualToString:@"paste-cancel"]) return YES;
    return [identifier hasPrefix:@"pane-"] &&
        [identifier rangeOfCharacterFromSet:[NSCharacterSet decimalDigitCharacterSet]].location != NSNotFound;
}

static void walk_elements(AXUIElementRef element, NSMutableDictionary *found, NSUInteger depth) {
    if (element == NULL || depth > 24 || found.count > 4096) return;
    NSString *identifier = element_identifier(element);
    if (identifier != nil && wanted_identifier(identifier)) {
        CGRect rect = element_rect(element);
        if (!CGRectIsNull(rect)) found[identifier] = rect_json(rect);
    }
    CFTypeRef children = copy_attribute(element, kAXChildrenAttribute);
    if (children == NULL) return;
    if (CFGetTypeID(children) == CFArrayGetTypeID()) {
        CFIndex count = CFArrayGetCount((CFArrayRef)children);
        for (CFIndex index = 0; index < count && index < 4096; index++) {
            walk_elements((AXUIElementRef)CFArrayGetValueAtIndex((CFArrayRef)children, index), found, depth + 1);
        }
    }
    CFRelease(children);
}

static NSArray *application_windows(pid_t pid) {
    AXUIElementRef application = AXUIElementCreateApplication(pid);
    CFTypeRef windows = copy_attribute(application, kAXWindowsAttribute);
    CFRelease(application);
    if (windows == NULL || CFGetTypeID(windows) != CFArrayGetTypeID()) {
        if (windows != NULL) CFRelease(windows);
        return @[];
    }
    NSMutableArray *result = [NSMutableArray array];
    CFIndex count = CFArrayGetCount((CFArrayRef)windows);
    for (CFIndex index = 0; index < count; index++) {
        AXUIElementRef window = (AXUIElementRef)CFArrayGetValueAtIndex((CFArrayRef)windows, index);
        CFRetain(window);
        [result addObject:(__bridge id)window];
    }
    CFRelease(windows);
    // The caller releases the retained window objects after inspection.
    return result;
}

static AXUIElementRef test_window(pid_t pid, NSMutableDictionary *elements) {
    NSArray *windows = application_windows(pid);
    AXUIElementRef selected = NULL;
    for (id item in windows) {
        AXUIElementRef window = (__bridge AXUIElementRef)item;
        NSMutableDictionary *candidate = [NSMutableDictionary dictionary];
        walk_elements(window, candidate, 0);
        if (candidate[@"pane-primary"] != nil || candidate[@"add-pick"] != nil) {
            selected = window;
            [elements addEntriesFromDictionary:candidate];
            break;
        }
    }
    for (id item in windows) {
        AXUIElementRef window = (__bridge AXUIElementRef)item;
        if (window != selected) CFRelease(window);
    }
    return selected;
}

static double primary_display_height(void) {
    return CGDisplayBounds(CGMainDisplayID()).size.height;
}

static CGPoint top_left_for_visible_frame(NSRect frame) {
    return CGPointMake(NSMinX(frame) + 30, primary_display_height() - NSMaxY(frame) + 30);
}

static void place_window(AXUIElementRef window, NSInteger requested_scale) {
    if (requested_scale <= 0) return;
    NSScreen *target = nil;
    for (NSScreen *screen in NSScreen.screens) {
        if (fabs(screen.backingScaleFactor - requested_scale) < 0.01) {
            target = screen;
            break;
        }
    }
    if (target == nil) fail(@"Requested backing scale has no attached screen");
    NSRect visible = target.visibleFrame;
    CGSize size = CGSizeMake(MIN(1280, NSWidth(visible) - 60), MIN(800, NSHeight(visible) - 60));
    CGPoint origin = top_left_for_visible_frame(visible);
    AXValueRef ax_size = AXValueCreate(kAXValueTypeCGSize, &size);
    AXValueRef ax_origin = AXValueCreate(kAXValueTypeCGPoint, &origin);
    AXError size_result = AXUIElementSetAttributeValue(window, kAXSizeAttribute, ax_size);
    AXError origin_result = AXUIElementSetAttributeValue(window, kAXPositionAttribute, ax_origin);
    CFRelease(ax_size);
    CFRelease(ax_origin);
    if (size_result != kAXErrorSuccess || origin_result != kAXErrorSuccess) {
        fail(@"Could not place the test window on the requested screen");
    }
    usleep(350000);
}

static double window_scale(CGRect rect) {
    CGPoint cocoa_point = CGPointMake(CGRectGetMidX(rect), primary_display_height() - CGRectGetMidY(rect));
    for (NSScreen *screen in NSScreen.screens) {
        if (NSPointInRect(cocoa_point, screen.frame)) return screen.backingScaleFactor;
    }
    return NSScreen.mainScreen.backingScaleFactor;
}

static void geometry(pid_t pid, NSInteger requested_scale) {
    activate_pid(pid);
    NSMutableDictionary *elements = [NSMutableDictionary dictionary];
    AXUIElementRef window = test_window(pid, elements);
    if (window == NULL) fail(@"Retty AX window or pane-primary was not found");
    place_window(window, requested_scale);
    CFRelease(window);
    // Read a fresh tree after any screen transition so both frame and scale
    // describe the same native layout.
    window = test_window(pid, elements);
    if (window == NULL) fail(@"Retty pane disappeared after window placement");
    CGRect frame = element_rect(window);
    CFRelease(window);
    if (CGRectIsNull(frame)) fail(@"Retty window has no native frame");
    double scale = window_scale(frame);
    if (requested_scale > 0 && fabs(scale - requested_scale) > 0.01) {
        fail(@"Window did not adopt the requested backing scale");
    }
    NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
    emit(@{@"pid": @(pid), @"window": rect_json(frame), @"elements": elements,
           @"scale": @(scale), @"executable": app.executableURL.path ?: @""});
}

static CGEventFlags parse_flags(NSString *text) {
    CGEventFlags flags = 0;
    for (NSString *part in [text componentsSeparatedByString:@","]) {
        if ([part isEqualToString:@"shift"]) flags |= kCGEventFlagMaskShift;
        else if ([part isEqualToString:@"ctrl"] || [part isEqualToString:@"control"]) flags |= kCGEventFlagMaskControl;
        else if ([part isEqualToString:@"alt"] || [part isEqualToString:@"option"]) flags |= kCGEventFlagMaskAlternate;
        else if ([part isEqualToString:@"cmd"] || [part isEqualToString:@"command"]) flags |= kCGEventFlagMaskCommand;
        else if (part.length != 0 && ![part isEqualToString:@"none"]) fail(@"Unknown event modifier");
    }
    return flags;
}

static void post_mouse(CGEventType type, CGPoint point, CGEventFlags flags) {
    CGEventRef event = CGEventCreateMouseEvent(NULL, type, point, kCGMouseButtonLeft);
    if (event == NULL) fail(@"Could not create native mouse event");
    CGEventSetFlags(event, flags);
    CGEventSetIntegerValueField(event, kCGMouseEventClickState, 1);
    CGEventPost(kCGHIDEventTap, event);
    CFRelease(event);
    usleep(60000);
}

static void mouse(pid_t pid, BOOL drag, NSArray<NSString *> *arguments) {
    if ((!drag && arguments.count != 3) || (drag && arguments.count != 5)) fail(@"Invalid mouse arguments");
    activate_pid(pid);
    CGPoint start = CGPointMake(arguments[0].doubleValue, arguments[1].doubleValue);
    CGEventFlags flags = parse_flags(drag ? arguments[4] : arguments[2]);
    post_mouse(kCGEventMouseMoved, start, flags);
    post_mouse(kCGEventLeftMouseDown, start, flags);
    if (drag) {
        CGPoint end = CGPointMake(arguments[2].doubleValue, arguments[3].doubleValue);
        for (int step = 1; step <= 6; step++) {
            CGPoint at = CGPointMake(start.x + (end.x - start.x) * step / 6.0,
                                     start.y + (end.y - start.y) * step / 6.0);
            post_mouse(kCGEventLeftMouseDragged, at, flags);
        }
        post_mouse(kCGEventLeftMouseUp, end, flags);
    } else {
        post_mouse(kCGEventLeftMouseUp, start, flags);
    }
    emit(@{@"native_events": @1});
}

static CGKeyCode key_code(NSString *name) {
    NSDictionary *codes = @{@"return": @36, @"up": @126, @"j": @38, @"c": @8,
                            @"d": @2, @"v": @9, @"escape": @53, @"1": @18,
                            @"a": @0, @"b": @11};
    NSNumber *code = codes[name];
    if (code == nil) fail(@"Unsupported test key");
    return code.unsignedShortValue;
}

static void key(pid_t pid, NSString *name, NSString *modifiers) {
    activate_pid(pid);
    CGEventFlags flags = parse_flags(modifiers);
    for (int down = 1; down >= 0; down--) {
        CGEventRef event = CGEventCreateKeyboardEvent(NULL, key_code(name), down != 0);
        if (event == NULL) fail(@"Could not create native keyboard event");
        CGEventSetFlags(event, flags);
        CGEventPost(kCGHIDEventTap, event);
        CFRelease(event);
        usleep(60000);
    }
    emit(@{@"native_events": @1});
}

static NSPasteboard *test_pasteboard(NSString *name) {
    NSPasteboard *board = [NSPasteboard pasteboardWithName:name];
    if (board == nil) fail(@"Could not create isolated pasteboard");
    return board;
}

static void paste(pid_t pid, NSString *board_name, NSString *payload_path) {
    NSData *bytes = [NSData dataWithContentsOfFile:payload_path];
    NSString *payload = [[NSString alloc] initWithData:bytes encoding:NSUTF8StringEncoding];
    if (payload == nil) fail(@"Invalid controlled paste fixture");
    NSPasteboard *board = test_pasteboard(board_name);
    [board clearContents];
    if (![board setString:payload forType:NSPasteboardTypeString]) fail(@"Could not set isolated pasteboard");
    key(pid, @"v", @"cmd");
}

static void clear_pasteboard(NSString *name) {
    NSPasteboard *board = test_pasteboard(name);
    [board clearContents];
    [board releaseGlobally];
    emit(@{@"cleared": @YES});
}

int main(int argc, const char *argv[]) {
    @autoreleasepool {
        if (argc < 2) fail(@"Missing native helper command");
        NSString *command = [NSString stringWithUTF8String:argv[1]];
        if ([command isEqualToString:@"permissions"] && argc == 2) {
            permissions();
            return 0;
        }
        BOOL action = [command isEqualToString:@"click"] || [command isEqualToString:@"drag"] ||
            [command isEqualToString:@"key"] || [command isEqualToString:@"paste"];
        if (!AXIsProcessTrusted() || (action && !post_access())) {
            fail(@"Native accessibility/post-event permission is unavailable");
        }
        if ([command isEqualToString:@"geometry"] && (argc == 3 || argc == 4)) {
            geometry(atoi(argv[2]), argc == 4 ? atoi(argv[3]) : 0);
        } else if ([command isEqualToString:@"click"] && argc == 6) {
            mouse(atoi(argv[2]), NO, @[[NSString stringWithUTF8String:argv[3]],
                  [NSString stringWithUTF8String:argv[4]], [NSString stringWithUTF8String:argv[5]]]);
        } else if ([command isEqualToString:@"drag"] && argc == 8) {
            NSMutableArray *arguments = [NSMutableArray array];
            for (int index = 3; index < 8; index++) [arguments addObject:[NSString stringWithUTF8String:argv[index]]];
            mouse(atoi(argv[2]), YES, arguments);
        } else if ([command isEqualToString:@"key"] && argc == 5) {
            key(atoi(argv[2]), [NSString stringWithUTF8String:argv[3]], [NSString stringWithUTF8String:argv[4]]);
        } else if ([command isEqualToString:@"paste"] && argc == 5) {
            paste(atoi(argv[2]), [NSString stringWithUTF8String:argv[3]], [NSString stringWithUTF8String:argv[4]]);
        } else if ([command isEqualToString:@"clear-pasteboard"] && argc == 3) {
            clear_pasteboard([NSString stringWithUTF8String:argv[2]]);
        } else {
            fail(@"Invalid native helper arguments");
        }
    }
    return 0;
}
