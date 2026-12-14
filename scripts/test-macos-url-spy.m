// In-process, read-only URL observation and private clipboard isolation for
// scripts/test-macos.py. This library is loaded only into the temporary app.
#import <Cocoa/Cocoa.h>
#import <objc/runtime.h>
#import <fcntl.h>
#import <stdint.h>
#import <stdlib.h>
#import <string.h>
#import <unistd.h>

typedef BOOL (*OpenURLFunction)(id, SEL, NSURL *);

static OpenURLFunction original_open_url;

static void record_url(NSURL *url) {
    const char *path = getenv("RETTY_TEST_URL_SPY_LOG");
    const char *text = url.absoluteString.UTF8String;
    if (path == NULL || text == NULL) return;
    size_t length = strlen(text);
    if (length == 0 || length > 16384) return;
    int fd = open(path, O_WRONLY | O_CREAT | O_APPEND | O_NOFOLLOW, 0600);
    if (fd < 0) return;
    uint8_t header[4] = {
        (uint8_t)(length >> 24), (uint8_t)(length >> 16),
        (uint8_t)(length >> 8), (uint8_t)length,
    };
    const void *parts[] = {header, text};
    size_t sizes[] = {sizeof(header), length};
    for (int part = 0; part < 2; part++) {
        size_t offset = 0;
        while (offset < sizes[part]) {
            ssize_t written = write(fd, (const char *)parts[part] + offset, sizes[part] - offset);
            if (written <= 0) break;
            offset += (size_t)written;
        }
    }
    close(fd);
}

static BOOL observed_open_url(id self, SEL selector, NSURL *url) {
    record_url(url);
    // Observation mode proves that the real NSWorkspace selector was reached,
    // but deliberately prevents a browser tab in the user's normal session.
    const char *mode = getenv("RETTY_TEST_URL_MODE");
    if (mode == NULL || strcmp(mode, "open") != 0) return YES;
    return original_open_url(self, selector, url);
}

static NSPasteboard *isolated_general_pasteboard(id self, SEL selector) {
    (void)self;
    (void)selector;
    const char *name = getenv("RETTY_TEST_PASTEBOARD");
    if (name == NULL || name[0] == '\0') return nil;
    return [NSPasteboard pasteboardWithName:[NSString stringWithUTF8String:name]];
}

__attribute__((constructor)) static void install_test_observers(void) {
    // The app shares its environment with its private daemon and PTY. Keep the
    // observer in the bundle client itself, not those descendant processes.
    if (getprogname() == NULL || strcmp(getprogname(), "retty") != 0) return;
    Method open_method = class_getInstanceMethod(NSWorkspace.class, @selector(openURL:));
    if (open_method != NULL) {
        original_open_url = (OpenURLFunction)method_getImplementation(open_method);
        method_setImplementation(open_method, (IMP)observed_open_url);
    }

    // Do not read, overwrite, or restore the user's actual clipboard. Rune's
    // reads in this one process use a unique named pasteboard instead.
    Method clipboard_method = class_getClassMethod(NSPasteboard.class, @selector(generalPasteboard));
    if (clipboard_method != NULL) {
        method_setImplementation(clipboard_method, (IMP)isolated_general_pasteboard);
    }
}
