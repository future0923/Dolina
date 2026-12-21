#import <AppKit/AppKit.h>
#import <UserNotifications/UserNotifications.h>

static void refreshBadge(void);
extern void pg_notification_callback(int code, const char *tag);
@interface PGNotificationDelegate : NSObject <UNUserNotificationCenterDelegate>
@end
@implementation PGNotificationDelegate
- (void)userNotificationCenter:(UNUserNotificationCenter *)center
       didReceiveNotificationResponse:(UNNotificationResponse *)response
                withCompletionHandler:(void (^)(void))done {
    if ([response.actionIdentifier isEqual:UNNotificationDefaultActionIdentifier]) {
        pg_notification_callback(0, response.notification.request.identifier.UTF8String);
    }
    done();
    dispatch_async(dispatch_get_main_queue(), ^{ refreshBadge(); });
}
- (void)userNotificationCenter:(UNUserNotificationCenter *)center
       willPresentNotification:(UNNotification *)notification
         withCompletionHandler:(void (^)(UNNotificationPresentationOptions))done {
    // Test notifications can be explicitly requested from the settings page.
    UNNotificationPresentationOptions options = UNNotificationPresentationOptionBanner | UNNotificationPresentationOptionList;
    if (notification.request.content.sound) options |= UNNotificationPresentationOptionSound;
    done(options);
}
@end

static UNUserNotificationCenter *center;
static PGNotificationDelegate *delegate;

void pg_notifications_prepare(void) {
    @autoreleasepool {
        // The UserNotifications framework aborts for a bare cargo executable.
        NSBundle *bundle = NSBundle.mainBundle;
        if (!bundle.bundleIdentifier || ![bundle.bundleURL.pathExtension isEqual:@"app"]) return;
        delegate = [PGNotificationDelegate new];
        center = UNUserNotificationCenter.currentNotificationCenter;
        center.delegate = delegate;
        [NSNotificationCenter.defaultCenter addObserverForName:NSApplicationWillTerminateNotification
            object:nil queue:NSOperationQueue.mainQueue usingBlock:^(NSNotification *note) {
                if (@available(macOS 13.0, *)) [center setBadgeCount:0 withCompletionHandler:nil];
            }];
    }
}

// The Dock reflects live requests, independently of delivered or dismissed banners.
// Keep the count and the system preference on the AppKit main queue.
static size_t pendingCount;
static bool badgesEnabled;

// AppKit controls the live tile. Also tell Notification Center the current
// count so delivery/activation cannot replace it with a stale system badge.
// Never put a snapshot on a banner: it may arrive after the question closed.
static void refreshBadge(void) {
    size_t count = badgesEnabled ? pendingCount : 0;
    NSDockTile *tile = NSApp.dockTile;
    tile.badgeLabel = count ? [NSString stringWithFormat:@"%zu", count] : nil;
    [tile display];
    if (@available(macOS 13.0, *)) {
        if (badgesEnabled) [center setBadgeCount:(NSInteger)count withCompletionHandler:nil];
    }
}

void pg_notifications_badge(size_t count) {
    dispatch_async(dispatch_get_main_queue(), ^{
        pendingCount = count;
        refreshBadge();
    });
}

void pg_notifications_check(bool request) {
    @autoreleasepool {
        if (!center) { pg_notification_callback(3, NULL); return; }
        [center getNotificationSettingsWithCompletionHandler:^(UNNotificationSettings *settings) {
            if (settings.authorizationStatus == UNAuthorizationStatusNotDetermined && request) {
                [center requestAuthorizationWithOptions:UNAuthorizationOptionAlert | UNAuthorizationOptionSound | UNAuthorizationOptionBadge
                    completionHandler:^(BOOL allowed, NSError *error) {
                        if (error) pg_notification_callback(3, NULL);
                        else pg_notifications_check(false);
                    }];
            } else {
                dispatch_async(dispatch_get_main_queue(), ^{
                    badgesEnabled = settings.authorizationStatus != UNAuthorizationStatusDenied &&
                        settings.badgeSetting == UNNotificationSettingEnabled;
                    refreshBadge();
                });
                pg_notification_callback(settings.authorizationStatus == UNAuthorizationStatusDenied ? 1 :
                    settings.authorizationStatus == UNAuthorizationStatusNotDetermined ? 2 : 0, NULL);
            }
        }];
    }
}

void pg_notifications_show(const char *tag, const char *body, bool sound) {
    @autoreleasepool {
        if (!center) { pg_notification_callback(3, NULL); return; }
        UNMutableNotificationContent *content = [UNMutableNotificationContent new];
        content.title = @"Dolina";
        content.body = [NSString stringWithUTF8String:body];
        if (sound) content.sound = UNNotificationSound.defaultSound;
        UNNotificationRequest *request = [UNNotificationRequest requestWithIdentifier:[NSString stringWithUTF8String:tag]
            content:content trigger:nil];
        [center addNotificationRequest:request withCompletionHandler:^(NSError *error) {
            if (error) pg_notification_callback(3, NULL);
            else dispatch_async(dispatch_get_main_queue(), ^{ refreshBadge(); });
        }];
    }
}

void pg_notifications_remove(const char *tag) {
    @autoreleasepool {
        NSArray *ids = @[[NSString stringWithUTF8String:tag]];
        [center removePendingNotificationRequestsWithIdentifiers:ids];
        [center removeDeliveredNotificationsWithIdentifiers:ids];
    }
}
