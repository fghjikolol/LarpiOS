// SPDX-License-Identifier: MIT
// For the simulator only (DYLD_INSERT_LIBRARIES): finds the Performance button in the running OneiOS app, opens the page,
// taps "Cool", waits for the answer that the workflow writes, and says what is on the page.

#import <UIKit/UIKit.h>

static UINavigationController *navigation(UIViewController *c) {
    if ([c isKindOfClass:[UINavigationController class]]) return (UINavigationController *)c;
    for (UIViewController *child in c.childViewControllers) {
        UINavigationController *found = navigation(child);
        if (found != nil) return found;
    }
    return nil;
}

static UIViewController *root(void) {
    for (UIScene *s in UIApplication.sharedApplication.connectedScenes) {
        if ([s isKindOfClass:[UIWindowScene class]]) return ((UIWindowScene *)s).windows.firstObject.rootViewController;
    }
    return nil;
}

static void after(double seconds, dispatch_block_t block) {
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(seconds * NSEC_PER_SEC)), dispatch_get_main_queue(), block);
}

static void tell(UITableViewController *page) {
    UITableView *t = page.tableView;
    for (NSInteger s = 0; s < t.numberOfSections; s++) {
        NSLog(@"TRY section %@", [page tableView:t titleForHeaderInSection:s]);
        for (NSInteger r = 0; r < [t numberOfRowsInSection:s]; r++) {
            UITableViewCell *cell = [page tableView:t cellForRowAtIndexPath:[NSIndexPath indexPathForRow:r inSection:s]];
            NSLog(@"TRY row %@%@%@", cell.textLabel.text,
                  cell.accessoryType == UITableViewCellAccessoryCheckmark ? @" [chosen]" : @"",
                  cell.accessoryView != nil ? @" [waits]" : @"");
        }
        NSLog(@"TRY footer %@", [page tableView:t titleForFooterInSection:s]);
    }
}

/// The simulator can take minutes to show the app: a look every second, 150 times.
static void look(int left) {
    UINavigationController *n = navigation(root());
    UIBarButtonItem *button = nil;
    for (UIBarButtonItem *b in n.viewControllers.firstObject.navigationItem.rightBarButtonItems) {
        if ([b.accessibilityIdentifier isEqual:@"org.oneios.keep.performance"]) button = b;
    }
    if (button == nil) {
        if (left == 0) NSLog(@"TRY no button");
        if (left > 0) after(1, ^{ look(left - 1); });
        return;
    }
    [button.primaryAction performWithSender:button target:nil];
    after(5, ^{
        UITableViewController *page = (UITableViewController *)n.topViewController;
        NSLog(@"TRY page %@ %@", NSStringFromClass([page class]), page.title);
        if (![page isKindOfClass:[UITableViewController class]]) return;
        tell(page);
        [page tableView:page.tableView didSelectRowAtIndexPath:[NSIndexPath indexPathForRow:0 inSection:0]];
        tell(page);
        NSLog(@"TRY asked");
        after(15, ^{
            tell(page);
            NSLog(@"TRY done");
        });
    });
}

__attribute__((constructor)) static void begin(void) {
    after(1, ^{ look(150); });
}
