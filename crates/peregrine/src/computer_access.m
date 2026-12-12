#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <QuartzCore/QuartzCore.h>

// Peregrine's own computer-control permission window and the drag panel that
// follows System Settings. macOS keeps both switches per app, so the user drags
// Peregrine itself into the list; Peregrine polls until the switch is on.

enum { PGAccessibility = 0, PGScreen = 1, PGCount = 2 };

static BOOL pg_screen_granted(void) {
    if (CGPreflightScreenCaptureAccess()) return YES;
    // The preflight answer is cached for the life of the process. Window titles
    // of other apps are only visible with the grant, and that answer is live.
    CFArrayRef list = CGWindowListCopyWindowInfo(
        kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID);
    if (!list) return NO;
    BOOL seen = NO;
    pid_t me = getpid();
    for (NSDictionary *info in (__bridge NSArray *)list) {
        if ([info[(id)kCGWindowOwnerPID] intValue] == me) continue;
        if ([info[(id)kCGWindowLayer] intValue] != 0) continue;
        NSString *owner = info[(id)kCGWindowOwnerName];
        if ([owner isEqualToString:@"Window Server"] || [owner isEqualToString:@"Dock"]) continue;
        if ([info[(id)kCGWindowName] length] > 0) { seen = YES; break; }
    }
    CFRelease(list);
    return seen;
}

// Printed by `peregrine --peregrine-permission-probe`, a copy of Peregrine
// started only to answer this.
void peregrine_computer_probe_print(void) {
    printf("%d %d\n", AXIsProcessTrusted() ? 1 : 0, pg_screen_granted() ? 1 : 0);
    fflush(stdout);
}

// macOS keeps the first "no" it gave a process for the rest of its life, so
// switching a permission on in System Settings never shows up in here. A "no"
// is therefore asked again from a fresh copy of Peregrine; it counts as this
// app because Peregrine started it.
static void pg_probe(BOOL *accessibility, BOOL *screen) {
    *accessibility = AXIsProcessTrusted();
    *screen = pg_screen_granted();
    if (*accessibility && *screen) return;
    NSString *executable = NSBundle.mainBundle.executablePath;
    if (!executable) return;
    NSTask *task = [NSTask new];
    task.executableURL = [NSURL fileURLWithPath:executable];
    task.arguments = @[@"--peregrine-permission-probe"];
    NSPipe *pipe = [NSPipe pipe];
    task.standardOutput = pipe;
    task.standardError = NSFileHandle.fileHandleWithNullDevice;
    task.standardInput = NSFileHandle.fileHandleWithNullDevice;
    // waitUntilExit pumps the caller's AppKit run loop, which can re-enter an
    // active GPUI entity update. The probe only prints two flags, so its pipe
    // cannot fill while waiting on the completion handler.
    dispatch_semaphore_t finished = dispatch_semaphore_create(0);
    task.terminationHandler = ^(NSTask *completed) { dispatch_semaphore_signal(finished); };
    if (![task launchAndReturnError:nil]) return;
    if (dispatch_semaphore_wait(finished, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC))) {
        if (task.running) [task terminate];
        return;
    }
    NSData *data = [pipe.fileHandleForReading readDataToEndOfFile];
    if (task.terminationStatus != 0) return;
    NSString *text = [[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding];
    NSArray<NSString *> *parts = [[text stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet]
        componentsSeparatedByString:@" "];
    if (parts.count != 2) return;
    *accessibility = *accessibility || [parts[0] isEqualToString:@"1"];
    *screen = *screen || [parts[1] isEqualToString:@"1"];
}

void peregrine_computer_permissions(bool *accessibility, bool *screen) {
    static NSLock *lock;
    static CFAbsoluteTime checked;
    static BOOL last0, last1;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ lock = [NSLock new]; });
    [lock lock];
    if (CFAbsoluteTimeGetCurrent() - checked > 0.4) {
        pg_probe(&last0, &last1);
        checked = CFAbsoluteTimeGetCurrent();
    }
    *accessibility = last0;
    *screen = last1;
    [lock unlock];
}

static NSString *pg_app_name(void) {
    NSString *name = [NSRunningApplication currentApplication].localizedName;
    return name.length ? name : @"Peregrine";
}

static NSString *pg_app_path(void) {
    NSString *bundle = NSBundle.mainBundle.bundlePath;
    return [bundle.pathExtension isEqualToString:@"app"] ? bundle : NSBundle.mainBundle.executablePath;
}

static NSColor *pg_dynamic(NSColor *dark, NSColor *light) {
    return [NSColor colorWithName:nil dynamicProvider:^NSColor *(NSAppearance *appearance) {
        BOOL isDark = [[appearance bestMatchFromAppearancesWithNames:@[NSAppearanceNameAqua, NSAppearanceNameDarkAqua]]
            isEqualToString:NSAppearanceNameDarkAqua];
        return isDark ? dark : light;
    }];
}

// Peregrine's mark on a rounded tile, drawn so the window needs no bundled icon.
static NSImage *pg_tile(CGFloat side) {
    return [NSImage imageWithSize:NSMakeSize(side, side) flipped:YES drawingHandler:^BOOL(NSRect rect) {
        CGFloat radius = side * 0.225;
        NSBezierPath *shape = [NSBezierPath bezierPathWithRoundedRect:NSInsetRect(rect, side * 0.02, side * 0.02)
                                                              xRadius:radius yRadius:radius];
        NSGradient *fill = [[NSGradient alloc] initWithColors:@[
            [NSColor colorWithSRGBRed:0.20 green:0.19 blue:0.18 alpha:1],
            [NSColor colorWithSRGBRed:0.09 green:0.09 blue:0.09 alpha:1]]];
        [fill drawInBezierPath:shape angle:90];
        [[NSColor colorWithWhite:1 alpha:0.12] setStroke];
        shape.lineWidth = MAX(1, side / 80);
        [shape stroke];
        CGFloat unit = side / 24 * 0.78, inset = (side - 24 * unit) / 2;
        CGPoint points[] = {{2, 9.5}, {12, 4}, {22, 9.5}, {15.8, 8.9}, {12, 20}, {8.2, 8.9}};
        NSBezierPath *mark = [NSBezierPath bezierPath];
        for (int i = 0; i < 6; i++) {
            NSPoint point = NSMakePoint(inset + points[i].x * unit, inset + points[i].y * unit + side * 0.02);
            if (i == 0) [mark moveToPoint:point]; else [mark lineToPoint:point];
        }
        [mark closePath];
        NSGradient *amber = [[NSGradient alloc] initWithColors:@[
            [NSColor colorWithSRGBRed:1.00 green:0.80 blue:0.36 alpha:1],
            [NSColor colorWithSRGBRed:0.93 green:0.62 blue:0.16 alpha:1]]];
        [amber drawInBezierPath:mark angle:-90];
        return YES;
    }];
}

static NSImage *pg_permission_icon(int which) {
    if (which == PGScreen) {
        NSString *path = @"/System/Applications/Utilities/Screenshot.app";
        if ([NSFileManager.defaultManager fileExistsAtPath:path]) return [NSWorkspace.sharedWorkspace iconForFile:path];
        return [NSImage imageWithSystemSymbolName:@"camera.viewfinder" accessibilityDescription:nil];
    }
    // The blue Accessibility badge: white ring, white figure.
    return [NSImage imageWithSize:NSMakeSize(112, 112) flipped:NO drawingHandler:^BOOL(NSRect rect) {
        NSRect disc = NSInsetRect(rect, 2, 2);
        NSBezierPath *outer = [NSBezierPath bezierPathWithOvalInRect:disc];
        NSGradient *blue = [[NSGradient alloc] initWithColors:@[
            [NSColor colorWithSRGBRed:0.36 green:0.74 blue:1 alpha:1],
            [NSColor colorWithSRGBRed:0.02 green:0.45 blue:0.93 alpha:1]]];
        [blue drawInBezierPath:outer angle:-90];
        NSBezierPath *ring = [NSBezierPath bezierPathWithOvalInRect:NSInsetRect(disc, 9, 9)];
        ring.lineWidth = 5;
        [NSColor.whiteColor setStroke];
        [ring stroke];
        NSImageSymbolConfiguration *config = [[NSImageSymbolConfiguration configurationWithPointSize:52 weight:NSFontWeightBold]
            configurationByApplyingConfiguration:[NSImageSymbolConfiguration configurationWithHierarchicalColor:NSColor.whiteColor]];
        NSImage *figure = [[NSImage imageWithSystemSymbolName:@"figure.arms.open" accessibilityDescription:nil]
            imageWithSymbolConfiguration:config];
        NSSize size = figure.size;
        [figure drawInRect:NSMakeRect(NSMidX(rect) - size.width / 2, NSMidY(rect) - size.height / 2, size.width, size.height)];
        return YES;
    }];
}

static NSTextField *pg_label(NSString *text, CGFloat size, NSFontWeight weight, NSColor *color) {
    NSTextField *label = [NSTextField labelWithString:text];
    label.font = [NSFont systemFontOfSize:size weight:weight];
    label.textColor = color;
    return label;
}

@interface PGFlipped : NSView
@end
@implementation PGFlipped
- (BOOL)isFlipped { return YES; }
@end

// Capsule button: the next switch to turn on is filled with the accent colour,
// the others are quiet, a finished one becomes plain 「已完成」 text.
@interface PGPill : NSButton
@property(nonatomic) BOOL primary;
@property(nonatomic) BOOL done;
@end

@implementation PGPill
- (instancetype)init {
    self = [super initWithFrame:NSMakeRect(0, 0, 64, 26)];
    self.bordered = NO;
    self.title = @"";
    self.focusRingType = NSFocusRingTypeDefault;
    return self;
}
- (BOOL)acceptsFirstMouse:(NSEvent *)event { return YES; }
- (void)resetCursorRects {
    if (!self.done) [self addCursorRect:self.bounds cursor:NSCursor.pointingHandCursor];
}
- (void)drawRect:(NSRect)dirty {
    NSRect bounds = self.bounds;
    NSString *text = self.done ? @"已完成 ✓" : @"允许";
    NSColor *ink;
    if (self.done) {
        ink = NSColor.labelColor;
    } else {
        NSBezierPath *capsule = [NSBezierPath bezierPathWithRoundedRect:bounds
                                                                xRadius:bounds.size.height / 2
                                                                yRadius:bounds.size.height / 2];
        NSColor *fill = self.primary ? NSColor.controlAccentColor
                                     : pg_dynamic([NSColor colorWithWhite:1 alpha:0.13], [NSColor colorWithWhite:0 alpha:0.07]);
        if (self.isHighlighted) fill = [fill blendedColorWithFraction:0.18 ofColor:NSColor.blackColor];
        [fill setFill];
        [capsule fill];
        ink = self.primary ? NSColor.whiteColor : NSColor.labelColor;
    }
    NSDictionary *attrs = @{NSFontAttributeName: [NSFont systemFontOfSize:14 weight:self.done ? NSFontWeightSemibold : NSFontWeightMedium],
                            NSForegroundColorAttributeName: ink};
    NSSize size = [text sizeWithAttributes:attrs];
    CGFloat x = self.done ? bounds.size.width - size.width : (bounds.size.width - size.width) / 2;
    [text drawAtPoint:NSMakePoint(x, (bounds.size.height - size.height) / 2) withAttributes:attrs];
}
- (void)drawFocusRingMask {
    NSRect bounds = self.bounds;
    [[NSBezierPath bezierPathWithRoundedRect:bounds xRadius:bounds.size.height / 2 yRadius:bounds.size.height / 2] fill];
}
- (NSRect)focusRingMaskBounds { return self.bounds; }
@end

@interface PGCard : PGFlipped
@property(nonatomic, strong) PGPill *pill;
@end
@implementation PGCard
- (instancetype)initWithFrame:(NSRect)frame which:(int)which {
    self = [super initWithFrame:frame];
    self.wantsLayer = YES;
    self.layer.cornerRadius = 20;
    self.layer.cornerCurve = kCACornerCurveContinuous;
    self.layer.borderWidth = 1;
    NSImageView *icon = [NSImageView imageViewWithImage:pg_permission_icon(which)];
    icon.imageScaling = NSImageScaleProportionallyUpOrDown;
    icon.frame = NSMakeRect(12, (frame.size.height - 56) / 2, 56, 56);
    [self addSubview:icon];
    NSTextField *title = pg_label(which == PGAccessibility ? @"辅助功能" : @"屏幕截图", 16, NSFontWeightBold, NSColor.labelColor);
    title.frame = NSMakeRect(85, 19, 330, 22);
    [self addSubview:title];
    NSString *about = which == PGAccessibility ? @"让 Peregrine 读取和操作应用界面" : @"Peregrine 通过截图判断该点哪里";
    NSTextField *detail = pg_label(about, 13, NSFontWeightRegular, NSColor.secondaryLabelColor);
    detail.frame = NSMakeRect(85, 43, 330, 18);
    [self addSubview:detail];
    self.pill = [[PGPill alloc] init];
    self.pill.frame = NSMakeRect(frame.size.width - 19 - 64, (frame.size.height - 26) / 2, 64, 26);
    self.pill.tag = which;
    [self addSubview:self.pill];
    return self;
}
- (BOOL)wantsUpdateLayer { return YES; }
- (void)updateLayer {
    [self.effectiveAppearance performAsCurrentDrawingAppearance:^{
        self.layer.backgroundColor = pg_dynamic([NSColor colorWithWhite:1 alpha:0.045], [NSColor colorWithWhite:1 alpha:0.6]).CGColor;
        self.layer.borderColor = pg_dynamic([NSColor colorWithWhite:1 alpha:0.10], [NSColor colorWithWhite:0 alpha:0.08]).CGColor;
    }];
}
@end

// The blue arrow pointing at the System Settings list.
@interface PGArrow : NSView
@end
@implementation PGArrow
- (void)drawRect:(NSRect)dirty {
    NSRect b = NSInsetRect(self.bounds, 2, 2);
    CGFloat midX = NSMidX(b), stem = b.size.width * 0.24, head = b.size.height * 0.5;
    NSBezierPath *arrow = [NSBezierPath bezierPath];
    [arrow moveToPoint:NSMakePoint(midX, NSMaxY(b))];
    [arrow lineToPoint:NSMakePoint(NSMaxX(b), NSMaxY(b) - head)];
    [arrow lineToPoint:NSMakePoint(midX + stem, NSMaxY(b) - head)];
    [arrow lineToPoint:NSMakePoint(midX + stem, NSMinY(b))];
    [arrow lineToPoint:NSMakePoint(midX - stem, NSMinY(b))];
    [arrow lineToPoint:NSMakePoint(midX - stem, NSMaxY(b) - head)];
    [arrow lineToPoint:NSMakePoint(NSMinX(b), NSMaxY(b) - head)];
    [arrow closePath];
    arrow.lineJoinStyle = NSLineJoinStyleRound;
    arrow.lineWidth = 3;
    [NSColor.whiteColor setStroke];
    [arrow stroke];
    [[NSColor colorWithSRGBRed:0.04 green:0.48 blue:1 alpha:1] setFill];
    [arrow fill];
}
@end

// The slot holding Peregrine. Dragging it hands System Settings the app bundle,
// as a single file URL. Promised-file types make macOS 27's privacy lists wait
// for a file that never arrives, so nothing else goes on the pasteboard.
@interface PGDragSlot : PGFlipped <NSDraggingSource>
@property(nonatomic, strong) NSView *content;
@property(nonatomic, strong) NSEvent *down;
@end

@implementation PGDragSlot
- (instancetype)initWithFrame:(NSRect)frame {
    self = [super initWithFrame:frame];
    self.wantsLayer = YES;
    self.layer.cornerRadius = 10;
    self.layer.cornerCurve = kCACornerCurveContinuous;
    self.layer.borderWidth = 1;
    self.content = [[PGFlipped alloc] initWithFrame:self.bounds];
    self.content.autoresizingMask = NSViewWidthSizable;
    NSImageView *icon = [NSImageView imageViewWithImage:pg_tile(30)];
    icon.frame = NSMakeRect(14, (frame.size.height - 30) / 2, 30, 30);
    [self.content addSubview:icon];
    NSTextField *name = pg_label(pg_app_name(), 14, NSFontWeightMedium, NSColor.labelColor);
    name.frame = NSMakeRect(54, (frame.size.height - 18) / 2, frame.size.width - 66, 18);
    [self.content addSubview:name];
    [self addSubview:self.content];
    self.toolTip = @"拖到上面的列表里";
    return self;
}
- (BOOL)wantsUpdateLayer { return YES; }
- (void)updateLayer {
    [self.effectiveAppearance performAsCurrentDrawingAppearance:^{
        self.layer.backgroundColor = pg_dynamic([NSColor colorWithWhite:1 alpha:0.04], [NSColor colorWithWhite:0 alpha:0.03]).CGColor;
        self.layer.borderColor = pg_dynamic([NSColor colorWithWhite:1 alpha:0.10], [NSColor colorWithWhite:0 alpha:0.10]).CGColor;
    }];
}
- (BOOL)acceptsFirstMouse:(NSEvent *)event { return YES; }
- (void)resetCursorRects { [self addCursorRect:self.bounds cursor:NSCursor.openHandCursor]; }
- (void)mouseDown:(NSEvent *)event { self.down = event; }
- (void)mouseUp:(NSEvent *)event { self.down = nil; }
- (void)mouseDragged:(NSEvent *)event {
    if (self.content.hidden || !self.down) return;
    NSPoint at = event.locationInWindow;
    NSPoint from = self.down.locationInWindow;
    if (hypot(at.x - from.x, at.y - from.y) < 3) return;
    NSURL *url = [NSURL fileURLWithPath:pg_app_path() isDirectory:YES];
    NSPasteboardItem *writer = [NSPasteboardItem new];
    [writer setData:[url.absoluteString dataUsingEncoding:NSUTF8StringEncoding] forType:NSPasteboardTypeFileURL];
    NSDraggingItem *item = [[NSDraggingItem alloc] initWithPasteboardWriter:writer];
    NSString *name = pg_app_name();
    NSShadow *shadow = [NSShadow new];
    shadow.shadowBlurRadius = 2;
    shadow.shadowColor = [NSColor colorWithWhite:0 alpha:0.6];
    NSDictionary *attrs = @{NSFontAttributeName: [NSFont systemFontOfSize:11 weight:NSFontWeightMedium],
                            NSForegroundColorAttributeName: NSColor.whiteColor,
                            NSShadowAttributeName: shadow};
    NSSize textSize = [name sizeWithAttributes:attrs];
    NSSize size = NSMakeSize(24 + textSize.width + 4, 22);
    NSImage *image = [NSImage imageWithSize:size flipped:NO drawingHandler:^BOOL(NSRect rect) {
        [pg_tile(20) drawInRect:NSMakeRect(0, 1, 20, 20)];
        [name drawAtPoint:NSMakePoint(24, (size.height - textSize.height) / 2) withAttributes:attrs];
        return YES;
    }];
    NSPoint local = [self convertPoint:at fromView:nil];
    [item setDraggingFrame:NSMakeRect(local.x - 10, local.y - 11, size.width, size.height) contents:image];
    self.content.hidden = YES;
    NSDraggingSession *session = [self beginDraggingSessionWithItems:@[item] event:self.down source:self];
    session.animatesToStartingPositionsOnCancelOrFail = YES;
    session.draggingFormation = NSDraggingFormationNone;
}
- (NSDragOperation)draggingSession:(NSDraggingSession *)session sourceOperationMaskForDraggingContext:(NSDraggingContext)context {
    return context == NSDraggingContextOutsideApplication ? NSDragOperationCopy : NSDragOperationNone;
}
- (BOOL)ignoreModifierKeysForDraggingSession:(NSDraggingSession *)session { return YES; }
- (void)draggingSession:(NSDraggingSession *)session endedAtPoint:(NSPoint)point operation:(NSDragOperation)operation {
    self.down = nil;
    if (operation == NSDragOperationNone) {
        self.content.hidden = NO;
        return;
    }
    // Taken by System Settings: the slot stays empty while the switch is
    // checked, and the panel closes once it reads as on. If it never does,
    // Peregrine comes back so the drag can be retried.
    __weak PGDragSlot *weak = self;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(6 * NSEC_PER_SEC)), dispatch_get_main_queue(), ^{
        PGDragSlot *slot = weak;
        if (!slot.window.isVisible) return;
        slot.content.alphaValue = 0;
        slot.content.hidden = NO;
        [NSAnimationContext runAnimationGroup:^(NSAnimationContext *context) {
            context.duration = 0.2;
            slot.content.animator.alphaValue = 1;
        }];
    });
}
@end

@interface PGAccess : NSObject <NSWindowDelegate>
@property(nonatomic, strong) NSWindow *window;
@property(nonatomic, strong) NSArray<PGCard *> *cards;
@property(nonatomic, strong) NSPanel *panel;
@property(nonatomic, strong) NSTextField *hint;
@property(nonatomic, strong) NSTimer *timer;
@property(nonatomic) int pending;
@property(nonatomic) BOOL granted0, granted1, probing;
@end

static PGAccess *pg_access;
static void (*pg_changed)(void);

// System Settings' main window, in Cocoa screen coordinates, while it is the
// active app.
static BOOL pg_settings_frame(NSRect *frame) {
    NSRunningApplication *settings = [NSRunningApplication runningApplicationsWithBundleIdentifier:@"com.apple.systempreferences"].firstObject;
    if (!settings || !settings.isActive) return NO;
    CFArrayRef list = CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID);
    if (!list) return NO;
    BOOL found = NO;
    for (NSDictionary *info in (__bridge NSArray *)list) {
        if ([info[(id)kCGWindowOwnerPID] intValue] != settings.processIdentifier || [info[(id)kCGWindowLayer] intValue] != 0) continue;
        CGRect bounds;
        if (!CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)info[(id)kCGWindowBounds], &bounds)) continue;
        if (bounds.size.width < 400 || bounds.size.height < 300) continue;
        CGFloat primary = NSScreen.screens.firstObject.frame.size.height;
        *frame = NSMakeRect(bounds.origin.x, primary - bounds.origin.y - bounds.size.height, bounds.size.width, bounds.size.height);
        found = YES;
        break;
    }
    CFRelease(list);
    return found;
}

@implementation PGAccess

- (BOOL)isGranted:(int)which { return which == PGAccessibility ? self.granted0 : self.granted1; }

- (void)build {
    CGFloat width = 600, top = 223, cardHeight = 80, gap = 18;
    CGFloat height = top + PGCount * cardHeight + (PGCount - 1) * gap + 41;
    NSWindow *window = [[NSWindow alloc] initWithContentRect:NSMakeRect(0, 0, width, height)
                                                   styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskFullSizeContentView
                                                     backing:NSBackingStoreBuffered
                                                       defer:NO];
    window.titlebarAppearsTransparent = YES;
    window.titleVisibility = NSWindowTitleHidden;
    window.title = @"开启 Peregrine 电脑控制";
    window.movableByWindowBackground = YES;
    window.releasedWhenClosed = NO;
    window.delegate = self;
    window.tabbingMode = NSWindowTabbingModeDisallowed;

    NSVisualEffectView *backdrop = [[NSVisualEffectView alloc] initWithFrame:NSMakeRect(0, 0, width, height)];
    backdrop.material = NSVisualEffectMaterialWindowBackground;
    backdrop.blendingMode = NSVisualEffectBlendingModeBehindWindow;
    backdrop.state = NSVisualEffectStateFollowsWindowActiveState;
    PGFlipped *root = [[PGFlipped alloc] initWithFrame:backdrop.bounds];
    root.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
    [backdrop addSubview:root];
    window.contentView = backdrop;

    NSImageView *logo = [NSImageView imageViewWithImage:pg_tile(104)];
    logo.frame = NSMakeRect((width - 52) / 2, 57, 52, 52);
    logo.imageScaling = NSImageScaleProportionallyUpOrDown;
    [root addSubview:logo];

    NSTextField *title = pg_label(@"开启 Peregrine 电脑控制", 26, NSFontWeightBold, NSColor.labelColor);
    title.alignment = NSTextAlignmentCenter;
    title.frame = NSMakeRect(20, 126, width - 40, 34);
    [root addSubview:title];

    NSTextField *subtitle = [NSTextField wrappingLabelWithString:
        @"Peregrine 需要以下权限来使用你 Mac 上的应用。\n只在你让 Agent 执行任务时使用这些权限。"];
    subtitle.font = [NSFont systemFontOfSize:13];
    subtitle.textColor = NSColor.secondaryLabelColor;
    subtitle.alignment = NSTextAlignmentCenter;
    subtitle.frame = NSMakeRect(40, 170, width - 80, 40);
    [root addSubview:subtitle];

    NSMutableArray *cards = [NSMutableArray array];
    for (int which = 0; which < PGCount; which++) {
        PGCard *card = [[PGCard alloc] initWithFrame:NSMakeRect(41, top + which * (cardHeight + gap), width - 82, cardHeight)
                                               which:which];
        card.pill.target = self;
        card.pill.action = @selector(allow:);
        [card.pill setAccessibilityLabel:which == PGAccessibility ? @"允许辅助功能" : @"允许屏幕截图"];
        [root addSubview:card];
        [cards addObject:card];
    }
    self.cards = cards;
    window.initialFirstResponder = root;
    self.window = window;
}

- (void)refresh {
    bool accessibility, screen;
    peregrine_computer_permissions(&accessibility, &screen);
    [self apply:accessibility screen:screen];
}

// Checking starts a copy of Peregrine, so the timer asks off the main thread
// and only one check runs at a time.
- (void)probe {
    if (self.probing) return;
    self.probing = YES;
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        bool accessibility, screen;
        peregrine_computer_permissions(&accessibility, &screen);
        dispatch_async(dispatch_get_main_queue(), ^{
            self.probing = NO;
            if (self.timer) [self apply:accessibility screen:screen];
        });
    });
}

- (void)apply:(BOOL)accessibility screen:(BOOL)screen {
    BOOL before0 = self.granted0, before1 = self.granted1;
    self.granted0 = accessibility;
    self.granted1 = screen;
    int next = -1;
    for (int which = 0; which < PGCount; which++) {
        if (![self isGranted:which]) { next = which; break; }
    }
    for (int which = 0; which < PGCount; which++) {
        PGPill *pill = self.cards[which].pill;
        BOOL done = [self isGranted:which];
        CGFloat w = done ? 90 : 64;
        NSRect frame = pill.frame;
        NSRect target = NSMakeRect(NSMaxX(self.cards[which].bounds) - 19 - w, frame.origin.y, w, frame.size.height);
        if (pill.done == done && pill.primary == (which == next) && NSEqualRects(frame, target)) continue;
        pill.done = done;
        pill.enabled = !done;
        pill.primary = which == next;
        pill.frame = target;
        pill.needsDisplay = YES;
        [self.window invalidateCursorRectsForView:pill];
    }
    if ((before0 != self.granted0 || before1 != self.granted1) && pg_changed) pg_changed();
    if (!self.timer) return;
    if (self.panel && [self isGranted:self.pending]) {
        [self closePanel];
        [NSApp activateIgnoringOtherApps:YES];
        [self.window makeKeyAndOrderFront:nil];
        [self.window makeFirstResponder:self.window.contentView];
    }
    if (self.granted0 && self.granted1) [self finish];
}

- (void)show {
    if (!self.window) [self build];
    [self refresh];
    if (!self.window.isVisible) [self.window center];
    [NSApp activateIgnoringOtherApps:YES];
    [self.window makeKeyAndOrderFront:nil];
    [self.window makeFirstResponder:self.window.contentView];
    [self startTimer];
}

- (void)startTimer {
    if (self.timer) return;
    self.timer = [NSTimer timerWithTimeInterval:0.15 target:self selector:@selector(tick) userInfo:nil repeats:YES];
    [NSRunLoop.currentRunLoop addTimer:self.timer forMode:NSRunLoopCommonModes];
}

- (void)allow:(PGPill *)sender {
    int which = (int)sender.tag;
    if ([self isGranted:which]) return;
    if (self.panel) [self closePanel];
    self.pending = which;
    NSString *pane = which == PGAccessibility ? @"Privacy_Accessibility" : @"Privacy_ScreenCapture";
    NSURL *url = [NSURL URLWithString:[@"x-apple.systempreferences:com.apple.preference.security?" stringByAppendingString:pane]];
    [NSWorkspace.sharedWorkspace openURL:url];
    [self showPanel];
}

- (void)showPanel {
    [self buildPanel];
    NSString *what = self.pending == PGAccessibility ? @"辅助功能" : @"录屏与系统录音";
    NSColor *muted = NSColor.secondaryLabelColor;
    NSFont *regular = [NSFont systemFontOfSize:14], *bold = [NSFont systemFontOfSize:14 weight:NSFontWeightSemibold];
    NSMutableAttributedString *text = [[NSMutableAttributedString alloc] init];
    void (^add)(NSString *, NSFont *, NSColor *) = ^(NSString *part, NSFont *font, NSColor *color) {
        [text appendAttributedString:[[NSAttributedString alloc] initWithString:part
            attributes:@{NSFontAttributeName: font, NSForegroundColorAttributeName: color}]];
    };
    add(@"把 ", regular, muted);
    add(pg_app_name(), bold, NSColor.labelColor);
    add(@" 拖到上面的列表中，以允许", regular, muted);
    add(what, bold, NSColor.labelColor);
    self.hint.attributedStringValue = text;
    self.panel.alphaValue = 0;
    [self startTimer];
}

- (void)buildPanel {
    CGFloat width = 530, height = 112;
    NSPanel *panel = [[NSPanel alloc] initWithContentRect:NSMakeRect(0, 0, width, height)
                                                styleMask:NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel
                                                  backing:NSBackingStoreBuffered
                                                    defer:NO];
    panel.opaque = NO;
    panel.backgroundColor = NSColor.clearColor;
    panel.hasShadow = YES;
    panel.level = NSFloatingWindowLevel;
    panel.hidesOnDeactivate = NO;
    panel.becomesKeyOnlyIfNeeded = YES;
    panel.releasedWhenClosed = NO;
    panel.collectionBehavior = NSWindowCollectionBehaviorMoveToActiveSpace | NSWindowCollectionBehaviorFullScreenAuxiliary;
    panel.appearance = [NSAppearance appearanceNamed:NSAppearanceNameDarkAqua];

    NSVisualEffectView *backdrop = [[NSVisualEffectView alloc] initWithFrame:NSMakeRect(0, 0, width, height)];
    backdrop.material = NSVisualEffectMaterialHUDWindow;
    backdrop.blendingMode = NSVisualEffectBlendingModeBehindWindow;
    backdrop.state = NSVisualEffectStateActive;
    backdrop.wantsLayer = YES;
    backdrop.layer.cornerRadius = 22;
    backdrop.layer.cornerCurve = kCACornerCurveContinuous;
    backdrop.layer.masksToBounds = YES;
    backdrop.layer.borderWidth = 1;
    backdrop.layer.borderColor = [NSColor colorWithWhite:1 alpha:0.12].CGColor;
    backdrop.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
    PGFlipped *root = [[PGFlipped alloc] initWithFrame:backdrop.bounds];
    root.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
    [backdrop addSubview:root];
    panel.contentView = backdrop;

    NSButton *back = [NSButton buttonWithImage:[NSImage imageWithSystemSymbolName:@"chevron.left" accessibilityDescription:@"回到 Peregrine"]
                                        target:self action:@selector(back)];
    back.bordered = NO;
    back.wantsLayer = YES;
    back.layer.cornerRadius = 14;
    back.layer.backgroundColor = [NSColor colorWithWhite:1 alpha:0.10].CGColor;
    back.contentTintColor = NSColor.labelColor;
    back.symbolConfiguration = [NSImageSymbolConfiguration configurationWithPointSize:13 weight:NSFontWeightSemibold];
    back.frame = NSMakeRect(18, 66 - 14, 28, 28);
    back.toolTip = @"回到 Peregrine";
    [root addSubview:back];

    PGArrow *arrow = [[PGArrow alloc] initWithFrame:NSMakeRect(64, 8, 30, 32)];
    arrow.wantsLayer = YES;
    [root addSubview:arrow];
    CABasicAnimation *nudge = [CABasicAnimation animationWithKeyPath:@"transform.translation.y"];
    nudge.fromValue = @0;
    nudge.toValue = @3;
    nudge.duration = 0.7;
    nudge.autoreverses = YES;
    nudge.repeatCount = HUGE_VALF;
    nudge.timingFunction = [CAMediaTimingFunction functionWithName:kCAMediaTimingFunctionEaseInEaseOut];
    [arrow.layer addAnimation:nudge forKey:@"nudge"];

    self.hint = [NSTextField labelWithString:@""];
    self.hint.frame = NSMakeRect(100, 15, width - 112, 20);
    self.hint.lineBreakMode = NSLineBreakByTruncatingTail;
    self.hint.autoresizingMask = NSViewWidthSizable;
    [root addSubview:self.hint];

    PGDragSlot *slot = [[PGDragSlot alloc] initWithFrame:NSMakeRect(62, 46, width - 72, 46)];
    slot.autoresizingMask = NSViewWidthSizable;
    [root addSubview:slot];
    self.panel = panel;
}

- (void)tick {
    [self probe];
    if (!self.panel) return;
    NSRect settings;
    if (!pg_settings_frame(&settings)) {
        if (self.panel.isVisible && NSEvent.pressedMouseButtons == 0) {
            [self.panel orderOut:nil];
            self.panel.alphaValue = 0;
        }
        return;
    }
    CGFloat inset = 10, left = MIN(200, settings.size.width * 0.27);
    NSRect frame = NSMakeRect(NSMinX(settings) + left, NSMinY(settings) + inset,
                              settings.size.width - left - inset, self.panel.frame.size.height);
    if (!NSEqualRects(frame, self.panel.frame)) [self.panel setFrame:frame display:YES];
    if (!self.panel.isVisible) {
        [self.panel orderFrontRegardless];
        [NSAnimationContext runAnimationGroup:^(NSAnimationContext *context) {
            context.duration = 0.18;
            self.panel.animator.alphaValue = 1;
        }];
    }
}

- (void)closePanel {
    [self.panel orderOut:nil];
    [self.panel close];
    self.panel = nil;
    self.hint = nil;
}

- (void)back {
    [self closePanel];
    [NSApp activateIgnoringOtherApps:YES];
    [self.window makeKeyAndOrderFront:nil];
    [self.window makeFirstResponder:self.window.contentView];
}

- (void)finish {
    [self.timer invalidate];
    self.timer = nil;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(0.9 * NSEC_PER_SEC)), dispatch_get_main_queue(), ^{
        if (self.granted0 && self.granted1) [self.window close];
    });
}

- (void)windowWillClose:(NSNotification *)notification {
    [self.timer invalidate];
    self.timer = nil;
    if (self.panel) [self closePanel];
    if (pg_changed) pg_changed();
}
@end

void peregrine_computer_setup(void (*changed)(void)) {
    dispatch_async(dispatch_get_main_queue(), ^{
        pg_changed = changed;
        if (!pg_access) pg_access = [PGAccess new];
        [pg_access show];
    });
}

/// Writes the icon of the app with this bundle id as a 128 px PNG.
bool peregrine_app_icon_png(const char *bundle_id, const char *out_path) {
    @autoreleasepool {
        if (!bundle_id || !out_path) return false;
        NSString *identifier = [NSString stringWithUTF8String:bundle_id];
        NSURL *url = [NSWorkspace.sharedWorkspace URLForApplicationWithBundleIdentifier:identifier];
        if (!url) return false;
        NSImage *icon = [NSWorkspace.sharedWorkspace iconForFile:url.path];
        if (!icon) return false;
        NSBitmapImageRep *bitmap = [[NSBitmapImageRep alloc] initWithBitmapDataPlanes:NULL pixelsWide:128 pixelsHigh:128
            bitsPerSample:8 samplesPerPixel:4 hasAlpha:YES isPlanar:NO colorSpaceName:NSDeviceRGBColorSpace
            bytesPerRow:0 bitsPerPixel:0];
        if (!bitmap) return false;
        [NSGraphicsContext saveGraphicsState];
        NSGraphicsContext.currentContext = [NSGraphicsContext graphicsContextWithBitmapImageRep:bitmap];
        [icon drawInRect:NSMakeRect(0, 0, 128, 128) fromRect:NSZeroRect operation:NSCompositingOperationCopy fraction:1.0];
        [NSGraphicsContext restoreGraphicsState];
        NSData *png = [bitmap representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
        NSString *path = [NSString stringWithUTF8String:out_path];
        NSString *partial = [path stringByAppendingString:@".part"];
        if (![png writeToFile:partial atomically:NO]) return false;
        return rename(partial.fileSystemRepresentation, path.fileSystemRepresentation) == 0;
    }
}

bool peregrine_app_display_name(const char *bundle_id, char *out, size_t size) {
    @autoreleasepool {
        if (!bundle_id || !out || size == 0) return false;
        NSString *identifier = [NSString stringWithUTF8String:bundle_id];
        NSURL *url = [NSWorkspace.sharedWorkspace URLForApplicationWithBundleIdentifier:identifier];
        if (!url) return false;
        // Asked from a process without localizations, macOS names apps in
        // English, so read the name for the user's language from the app.
        NSBundle *bundle = [NSBundle bundleWithURL:url];
        NSString *language = [NSBundle preferredLocalizationsFromArray:bundle.localizations
                                                        forPreferences:NSLocale.preferredLanguages].firstObject;
        NSDictionary *strings = nil;
        NSString *loctable = [bundle pathForResource:@"InfoPlist" ofType:@"loctable"];
        if (loctable && language) {
            id table = [NSDictionary dictionaryWithContentsOfFile:loctable][language];
            if ([table isKindOfClass:NSDictionary.class]) strings = table;
        }
        if (!strings && language) {
            NSString *path = [bundle pathForResource:@"InfoPlist" ofType:@"strings" inDirectory:nil forLocalization:language];
            if (path) strings = [NSDictionary dictionaryWithContentsOfFile:path];
        }
        id localized = strings[@"CFBundleDisplayName"] ?: strings[@"CFBundleName"];
        NSString *name = [localized isKindOfClass:NSString.class] && [localized length] > 0
            ? localized : [NSFileManager.defaultManager displayNameAtPath:url.path];
        if ([name.pathExtension isEqualToString:@"app"]) name = name.stringByDeletingPathExtension;
        if (name.length == 0) return false;
        return [name getCString:out maxLength:size encoding:NSUTF8StringEncoding];
    }
}

// The 「正在控制」 badge: a purple pill laid exactly over the close, minimize
// and zoom buttons of each window an agent is operating. It takes the mouse
// so those buttons show no hover and take no clicks while it is up, never
// takes focus, follows the window as it moves, and stays out of screenshots.

static const CGFloat PGBadgeWidth = 72, PGBadgeHeight = 26, PGBadgeInset = 10, PGBadgeTop = 5;
static const CGFloat PGBadgePadX = 8, PGBadgePadY = 6;

@interface PGBadgeView : NSView
@end

@implementation PGBadgeView
- (BOOL)acceptsFirstMouse:(NSEvent *)event { return YES; }
- (NSView *)hitTest:(NSPoint)point { return NSPointInRect([self convertPoint:point fromView:self.superview], self.bounds) ? self : nil; }
- (void)mouseDown:(NSEvent *)event {}
- (void)mouseUp:(NSEvent *)event {}
- (void)rightMouseDown:(NSEvent *)event {}
- (void)otherMouseDown:(NSEvent *)event {}
- (void)resetCursorRects { [self addCursorRect:self.bounds cursor:NSCursor.arrowCursor]; }

- (void)drawRect:(NSRect)dirty {
    NSRect bounds = NSInsetRect(self.bounds, 0.5, 0.5);
    CGFloat radius = bounds.size.height / 2;
    NSBezierPath *pill = [NSBezierPath bezierPathWithRoundedRect:bounds xRadius:radius yRadius:radius];
    NSGradient *fill = [[NSGradient alloc]
        initWithStartingColor:[NSColor colorWithSRGBRed:0.55 green:0.49 blue:0.99 alpha:1]
                  endingColor:[NSColor colorWithSRGBRed:0.40 green:0.33 blue:0.91 alpha:1]];
    [fill drawInBezierPath:pill angle:-90];
    [[NSColor colorWithWhite:1 alpha:0.24] setStroke];
    pill.lineWidth = 1;
    [pill stroke];

    NSPoint center = NSMakePoint(NSMidX(self.bounds), NSMidY(self.bounds));
    NSRect screen = NSMakeRect(center.x - 10, center.y - 6.5, 20, 13);
    NSBezierPath *frame = [NSBezierPath bezierPathWithRoundedRect:screen xRadius:2.6 yRadius:2.6];
    frame.lineWidth = 1.6;
    [NSColor.whiteColor set];
    [frame stroke];

    [NSGraphicsContext saveGraphicsState];
    [[NSBezierPath bezierPathWithRoundedRect:NSInsetRect(screen, 0.8, 0.8) xRadius:2 yRadius:2] addClip];
    [[NSBezierPath bezierPathWithOvalInRect:NSMakeRect(center.x + 1.3, center.y - 0.6, 4.6, 4.6)] fill];
    [[NSBezierPath bezierPathWithOvalInRect:NSMakeRect(center.x - 0.6, center.y - 9.2, 8.4, 7.6)] fill];
    [NSGraphicsContext restoreGraphicsState];
}
@end

@interface PGBadges : NSObject
@property(nonatomic, strong) NSMutableDictionary<NSNumber *, NSPanel *> *panels;
// Per window: the pill's rect relative to the window's top-left corner, and
// the window size it was measured at.
@property(nonatomic, strong) NSMutableDictionary<NSNumber *, NSArray<NSValue *> *> *places;
@property(nonatomic, strong) NSMutableSet<NSNumber *> *measuring;
@property(nonatomic, strong) NSTimer *timer;
@end

static PGBadges *pg_badges;

// Where the window is on screen, in top-left screen coordinates, and whose it
// is, while it is showing.
static BOOL pg_window_bounds(CGWindowID window, CGRect *bounds, pid_t *pid) {
    CFArrayRef list = CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow, window);
    if (!list) return NO;
    BOOL found = NO;
    NSDictionary *info = ((__bridge NSArray *)list).firstObject;
    if (info && [info[(id)kCGWindowNumber] unsignedIntValue] == window && [info[(id)kCGWindowIsOnscreen] boolValue]
        && CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)info[(id)kCGWindowBounds], bounds)
        && bounds->size.width >= PGBadgeWidth + 2 * PGBadgeInset && bounds->size.height >= PGBadgeHeight + 2 * PGBadgeTop) {
        *pid = [info[(id)kCGWindowOwnerPID] intValue];
        found = YES;
    }
    CFRelease(list);
    return found;
}

static BOOL pg_element_frame(AXUIElementRef element, CGRect *frame) {
    CFTypeRef position = NULL, size = NULL;
    CGPoint origin;
    CGSize extent;
    BOOL ok = AXUIElementCopyAttributeValue(element, kAXPositionAttribute, &position) == kAXErrorSuccess && position
        && AXUIElementCopyAttributeValue(element, kAXSizeAttribute, &size) == kAXErrorSuccess && size
        && AXValueGetValue(position, kAXValueTypeCGPoint, &origin) && AXValueGetValue(size, kAXValueTypeCGSize, &extent);
    if (ok) *frame = CGRectMake(origin.x, origin.y, extent.width, extent.height);
    if (position) CFRelease(position);
    if (size) CFRelease(size);
    return ok;
}

// The window's close, minimize and zoom buttons together, relative to its
// top-left corner. Asks the app over Accessibility, so never on the main thread.
static BOOL pg_traffic_lights(pid_t pid, CGRect bounds, CGRect *lights) {
    if (!AXIsProcessTrusted()) return NO;
    AXUIElementRef app = AXUIElementCreateApplication(pid);
    if (!app) return NO;
    AXUIElementSetMessagingTimeout(app, 0.5);
    CFArrayRef windows = NULL;
    BOOL found = NO;
    if (AXUIElementCopyAttributeValue(app, kAXWindowsAttribute, (CFTypeRef *)&windows) == kAXErrorSuccess && windows) {
        for (CFIndex index = 0; index < CFArrayGetCount(windows); index++) {
            AXUIElementRef window = (AXUIElementRef)CFArrayGetValueAtIndex(windows, index);
            CGRect frame;
            if (!pg_element_frame(window, &frame) || fabs(frame.origin.x - bounds.origin.x) > 2
                || fabs(frame.origin.y - bounds.origin.y) > 2 || fabs(frame.size.width - bounds.size.width) > 2
                || fabs(frame.size.height - bounds.size.height) > 2) continue;
            CFStringRef names[] = {kAXCloseButtonAttribute, kAXMinimizeButtonAttribute, kAXZoomButtonAttribute};
            CGRect all = CGRectNull;
            for (size_t which = 0; which < 3; which++) {
                CFTypeRef button = NULL;
                CGRect rect;
                if (AXUIElementCopyAttributeValue(window, names[which], &button) == kAXErrorSuccess && button
                    && pg_element_frame((AXUIElementRef)button, &rect) && rect.size.width > 0 && rect.size.height > 0) {
                    all = CGRectUnion(all, rect);
                }
                if (button) CFRelease(button);
            }
            if (!CGRectIsNull(all) && CGRectContainsRect(frame, all) && all.size.width < 160 && all.size.height < 40) {
                *lights = CGRectOffset(all, -frame.origin.x, -frame.origin.y);
                found = YES;
            }
            break;
        }
        CFRelease(windows);
    }
    CFRelease(app);
    return found;
}

// The pill relative to the window's top-left corner: over the buttons when
// they were found, else where they usually are.
static CGRect pg_badge_place(pid_t pid, CGRect bounds) {
    CGRect lights;
    if (!pg_traffic_lights(pid, bounds, &lights)) {
        return CGRectMake(PGBadgeInset, PGBadgeTop, PGBadgeWidth, PGBadgeHeight);
    }
    CGFloat width = MAX(lights.size.width + 2 * PGBadgePadX, 56);
    CGFloat height = MAX(lights.size.height + 2 * PGBadgePadY, 22);
    return CGRectMake(round(CGRectGetMidX(lights) - width / 2), round(CGRectGetMidY(lights) - height / 2), round(width), round(height));
}

@implementation PGBadges
- (instancetype)init {
    if ((self = [super init])) {
        _panels = [NSMutableDictionary dictionary];
        _places = [NSMutableDictionary dictionary];
        _measuring = [NSMutableSet set];
    }
    return self;
}

- (NSPanel *)panel {
    NSPanel *panel = [[NSPanel alloc] initWithContentRect:NSMakeRect(0, 0, PGBadgeWidth, PGBadgeHeight)
                                                styleMask:NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel
                                                  backing:NSBackingStoreBuffered
                                                    defer:NO];
    panel.releasedWhenClosed = NO;
    panel.opaque = NO;
    panel.backgroundColor = NSColor.clearColor;
    panel.hasShadow = NO;
    panel.ignoresMouseEvents = NO;
    panel.acceptsMouseMovedEvents = YES;
    panel.hidesOnDeactivate = NO;
    panel.sharingType = NSWindowSharingNone;
    panel.level = NSNormalWindowLevel;
    panel.collectionBehavior = NSWindowCollectionBehaviorTransient | NSWindowCollectionBehaviorIgnoresCycle
        | NSWindowCollectionBehaviorFullScreenAuxiliary;
    panel.contentView = [[PGBadgeView alloc] initWithFrame:NSMakeRect(0, 0, PGBadgeWidth, PGBadgeHeight)];
    panel.alphaValue = 0;
    return panel;
}

- (void)show:(NSArray<NSNumber *> *)windows {
    NSSet<NSNumber *> *wanted = [NSSet setWithArray:windows];
    for (NSNumber *window in self.panels.allKeys) {
        if ([wanted containsObject:window]) continue;
        [self.panels[window] orderOut:nil];
        [self.panels removeObjectForKey:window];
        [self.places removeObjectForKey:window];
    }
    for (NSNumber *window in windows) {
        if (!self.panels[window]) self.panels[window] = [self panel];
    }
    [self follow];
    if (self.panels.count == 0) {
        [self.timer invalidate];
        self.timer = nil;
    } else if (!self.timer) {
        __weak PGBadges *weak = self;
        self.timer = [NSTimer timerWithTimeInterval:0.2 repeats:YES block:^(NSTimer *timer) { [weak follow]; }];
        [NSRunLoop.mainRunLoop addTimer:self.timer forMode:NSRunLoopCommonModes];
    }
}

- (void)follow {
    [self.panels enumerateKeysAndObjectsUsingBlock:^(NSNumber *window, NSPanel *panel, BOOL *stop) {
        CGRect bounds;
        pid_t pid = 0;
        if (!pg_window_bounds(window.unsignedIntValue, &bounds, &pid)) {
            if (panel.isVisible) [panel orderOut:nil];
            panel.alphaValue = 0;
            return;
        }
        NSArray<NSValue *> *place = self.places[window];
        if (!place || !CGSizeEqualToSize(place[1].sizeValue, bounds.size)) {
            [self measure:window pid:pid bounds:bounds];
            if (!place) return;
        }
        CGRect relative = place[0].rectValue;
        CGFloat primary = NSScreen.screens.firstObject.frame.size.height;
        NSRect target = NSMakeRect(bounds.origin.x + relative.origin.x,
                                   primary - bounds.origin.y - relative.origin.y - relative.size.height,
                                   relative.size.width, relative.size.height);
        if (!NSEqualRects(panel.frame, target)) {
            [panel setFrame:target display:NO];
            panel.contentView.frame = NSMakeRect(0, 0, target.size.width, target.size.height);
            panel.contentView.needsDisplay = YES;
            [panel invalidateCursorRectsForView:panel.contentView];
        }
        BOOL appearing = !panel.isVisible;
        [panel orderWindow:NSWindowAbove relativeTo:window.integerValue];
        if (appearing) {
            [NSAnimationContext runAnimationGroup:^(NSAnimationContext *context) {
                context.duration = 0.18;
                context.timingFunction = [CAMediaTimingFunction functionWithName:kCAMediaTimingFunctionEaseOut];
                panel.animator.alphaValue = 1;
            }];
        }
    }];
}

// Finds the window's buttons off the main thread: a busy app can take a
// moment to answer, and Peregrine's own window must not wait for it.
- (void)measure:(NSNumber *)window pid:(pid_t)pid bounds:(CGRect)bounds {
    if ([self.measuring containsObject:window]) return;
    [self.measuring addObject:window];
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        CGRect place = pg_badge_place(pid, bounds);
        dispatch_async(dispatch_get_main_queue(), ^{
            [self.measuring removeObject:window];
            if (!self.panels[window]) return;
            self.places[window] = @[[NSValue valueWithRect:NSRectFromCGRect(place)], [NSValue valueWithSize:NSSizeFromCGSize(bounds.size)]];
            [self follow];
        });
    });
}
@end

/// Shows the badge over exactly these windows; an empty list removes them all.
void peregrine_computer_badges(const uint32_t *windows, size_t count) {
    NSMutableArray<NSNumber *> *list = [NSMutableArray arrayWithCapacity:count];
    for (size_t index = 0; index < count; index++) [list addObject:@(windows[index])];
    dispatch_async(dispatch_get_main_queue(), ^{
        if (!pg_badges) pg_badges = [PGBadges new];
        [pg_badges show:list];
    });
}

/// GPUI's view draws a frame whenever AppKit asks it to display, even while its
/// display link is stopped because other windows cover the window.
void peregrine_draw_covered_windows(void) {
    for (NSWindow *window in NSApp.windows) {
        if (!window.isVisible || (window.occlusionState & NSWindowOcclusionStateVisible)) continue;
        for (NSView *view in window.contentView.subviews) [view setNeedsDisplay:YES];
    }
}
