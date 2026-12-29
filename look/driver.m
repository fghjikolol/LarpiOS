// Drives OneiOS.app in Apple's simulator for a look at its performance rows (app-look.yml). Not shipped.
#import <UIKit/UIKit.h>

static UITableViewController *overview(UIViewController *at)
{
    if ([at isKindOfClass:UITableViewController.class] &&
        [NSStringFromClass(at.class) isEqualToString:@"OneiOSOverviewViewController"])
        return (UITableViewController *)at;
    for (UIViewController *child in at.childViewControllers) {
        UITableViewController *found = overview(child);
        if (found) return found;
    }
    return nil;
}

static UITableViewController *table(void)
{
    for (UIScene *scene in UIApplication.sharedApplication.connectedScenes) {
        if (![scene isKindOfClass:UIWindowScene.class]) continue;
        for (UIWindow *window in ((UIWindowScene *)scene).windows) {
            UITableViewController *found = overview(window.rootViewController);
            if (found) return found;
        }
    }
    return nil;
}

static void say(NSString *what)
{
    NSLog(@"LOOK %@", what);
    NSString *path = @"/private/var/oneios/run/look.log";
    NSString *old = [NSString stringWithContentsOfFile:path encoding:NSUTF8StringEncoding error:NULL] ?: @"";
    [[old stringByAppendingFormat:@"%@\n", what] writeToFile:path atomically:YES encoding:NSUTF8StringEncoding error:NULL];
}

static void at(double seconds, dispatch_block_t block)
{
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(seconds * NSEC_PER_SEC)), dispatch_get_main_queue(), block);
}

static void rows(NSString *when)
{
    UITableView *t = table().tableView;
    NSInteger n = [t numberOfRowsInSection:0];
    for (NSInteger i = 7; i < n; i++) {
        UITableViewCell *cell = [t.dataSource tableView:t cellForRowAtIndexPath:[NSIndexPath indexPathForRow:i inSection:0]];
        say([NSString stringWithFormat:@"%@ row %ld: %@ = %@, picture %@", when, (long)i, cell.textLabel.text,
                                       cell.detailTextLabel.text, cell.imageView.image ? @"yes" : @"no"]);
    }
    say([NSString stringWithFormat:@"%@ rows in the first section: %ld, words below: %@", when, (long)n,
                                   [t.dataSource tableView:t titleForFooterInSection:0]]);
}

static void tap(NSInteger row)
{
    UITableViewController *c = table();
    NSIndexPath *path = [NSIndexPath indexPathForRow:row inSection:0];
    [c.tableView scrollToRowAtIndexPath:path atScrollPosition:UITableViewScrollPositionMiddle animated:NO];
    [c tableView:c.tableView didSelectRowAtIndexPath:path];
}

static void sheet(NSString *when)
{
    UIAlertController *alert = (UIAlertController *)table().presentedViewController;
    if (![alert isKindOfClass:UIAlertController.class]) { say([when stringByAppendingString:@" no sheet"]); return; }
    NSMutableArray *titles = [NSMutableArray array];
    for (UIAlertAction *a in alert.actions) [titles addObject:a.title ?: @"?"];
    say([NSString stringWithFormat:@"%@ sheet: %@ | %@ | %@", when, alert.title, alert.message, [titles componentsJoinedByString:@" / "]]);
}

// What the tapped choice does.
static void choose(NSInteger index)
{
    UIAlertController *alert = (UIAlertController *)table().presentedViewController;
    UIAlertAction *action = alert.actions[(NSUInteger)index];
    void (^handler)(UIAlertAction *) = [action valueForKey:@"handler"];
    [alert dismissViewControllerAnimated:NO completion:^{ handler(action); }];
}

__attribute__((constructor)) static void start(void)
{
    [NSNotificationCenter.defaultCenter addObserverForName:UIApplicationDidFinishLaunchingNotification object:nil queue:nil
                                                usingBlock:^(NSNotification *note) {
        (void)note;
        say(@"launched");
        at(6, ^{ rows(@"start:"); [table().tableView scrollToRowAtIndexPath:[NSIndexPath indexPathForRow:8 inSection:0] atScrollPosition:UITableViewScrollPositionMiddle animated:NO]; });
        at(20, ^{ tap(7); });
        at(23, ^{ sheet(@"performance"); });
        at(36, ^{ choose(0); });
        at(37, ^{ rows(@"asked:"); });
        at(43, ^{ rows(@"answered:"); });
        at(56, ^{ tap(8); });
        at(59, ^{ sheet(@"naps"); });
        at(72, ^{ choose(2); });
        at(80, ^{ rows(@"no answer:"); say(@"done"); });
    }];
}
