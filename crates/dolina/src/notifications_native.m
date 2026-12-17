#import <AppKit/AppKit.h>
#import <UserNotifications/UserNotifications.h>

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
    }
}

// The Dock reflects live requests, independently of delivered or dismissed banners.
// Keep the count and the system preference on the AppKit main queue.
static size_t pendingCount;
static bool badgesEnabled;

static void refreshBadge(void) {
    NSApp.dockTile.badgeLabel = badgesEnabled && pendingCount
        ? [NSString stringWithFormat:@"%zu", pendingCount] : nil;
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
                    badgesEnabled = settings.badgeSetting == UNNotificationSettingEnabled;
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
