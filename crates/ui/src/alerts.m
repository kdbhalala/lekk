#import <AppKit/AppKit.h>
#import <UserNotifications/UserNotifications.h>

typedef void (*Selection)(const char *);
@interface LekkAlerts : NSObject <UNUserNotificationCenterDelegate>
@property Selection selectAgent;
@end
@implementation LekkAlerts
- (void)userNotificationCenter:(UNUserNotificationCenter *)center
       willPresentNotification:(UNNotification *)note
         withCompletionHandler:(void (^)(UNNotificationPresentationOptions))finish {
    finish(UNNotificationPresentationOptionBanner);
}
- (void)userNotificationCenter:(UNUserNotificationCenter *)center
 didReceiveNotificationResponse:(UNNotificationResponse *)response
         withCompletionHandler:(void (^)(void))finish {
    self.selectAgent(response.notification.request.identifier.UTF8String);
    finish();
}
@end

static LekkAlerts *delegate;
void lekk_alert_init(Selection selectAgent) {
    if (![NSBundle.mainBundle.bundleIdentifier isEqualToString:@"dev.lekk.app"]) return;
    delegate = [LekkAlerts new];
    delegate.selectAgent = selectAgent;
    UNUserNotificationCenter *center = UNUserNotificationCenter.currentNotificationCenter;
    center.delegate = delegate;
    [center requestAuthorizationWithOptions:UNAuthorizationOptionAlert | UNAuthorizationOptionBadge | UNAuthorizationOptionSound
                          completionHandler:^(BOOL allowed, NSError *error) {
        (void)allowed;
        if (error) NSLog(@"Lekk alerts: %@", error);
    }];
}
void lekk_alert(const char *id, const char *title, const char *body, bool selected, bool sound) {
    if (!delegate || (selected && NSApp.isActive)) return;
    UNMutableNotificationContent *content = [UNMutableNotificationContent new];
    content.title = @(title);
    content.body = @(body);
    if (sound) content.sound = UNNotificationSound.defaultSound;
    UNNotificationRequest *request = [UNNotificationRequest requestWithIdentifier:@(id) content:content trigger:nil];
    [UNUserNotificationCenter.currentNotificationCenter addNotificationRequest:request withCompletionHandler:nil];
}
void lekk_badge(size_t count) {
    NSApp.dockTile.badgeLabel = count ? [NSString stringWithFormat:@"%zu", count] : nil;
}

/// Start macOS dictation, as Edit > Start Dictation does. It types into the focused text input.
void lekk_start_dictation(void) {
    [NSApp sendAction:NSSelectorFromString(@"startDictation:") to:nil from:nil];
}
