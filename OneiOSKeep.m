// SPDX-License-Identifier: MIT
// OneiOS Keep inside iOS: a "Performance" button in the OneiOS app, whatever version of it, and the page behind it.
//
// Android's half (module/keep.sh) lays this library into the app for the session. The two talk through two small files
// in the app's own exchange folder: keep.json (Android writes what is on) and keep.request (the app writes a choice).
// Nothing of the app is replaced: the button joins the first page's navigation bar when that is on screen.

#import <UIKit/UIKit.h>

static NSString *const kRunDir = @"/private/var/oneios/run";
static NSString *const kReport = @"keep.json";
static NSString *const kRequest = @"keep.request";
// Android writes the report every half minute at least.
static const NSTimeInterval kOldAfter = 90;
static const NSTimeInterval kAnswerWithin = 20;

static NSString *in_run_dir(NSString *name) { return [kRunDir stringByAppendingPathComponent:name]; }

static NSDictionary *read_json(NSString *path) {
    NSData *data = [NSData dataWithContentsOfFile:path];
    if (data == nil || data.length > 1 << 20) return nil;
    id value = [NSJSONSerialization JSONObjectWithData:data options:0 error:NULL];
    return [value isKindOfClass:[NSDictionary class]] ? value : nil;
}

static NSString *text_of(NSDictionary *d, NSString *key) {
    id value = d[key];
    return [value isKindOfClass:[NSString class]] ? value : @"";
}

static NSNumber *number_of(NSDictionary *d, NSString *key) {
    id value = d[key];
    return [value isKindOfClass:[NSNumber class]] ? value : @0;
}

/// What Android said last; nil when nobody is there.
static NSDictionary *fresh_report(void) {
    NSString *path = in_run_dir(kReport);
    NSDate *written = [[NSFileManager defaultManager] attributesOfItemAtPath:path error:NULL][NSFileModificationDate];
    if (written == nil || -written.timeIntervalSinceNow > kOldAfter) return nil;
    NSDictionary *report = read_json(path);
    return [number_of(report, @"version") integerValue] == 1 ? report : nil;
}

@interface OneiOSKeepController : UITableViewController
@end

@implementation OneiOSKeepController {
    NSArray<NSArray *> *_modes;
    NSArray<NSArray *> *_naps;
    NSDictionary *_report;
    NSTimer *_timer;
    // The choice that Android has not answered yet: "mode" or "nap", its value, its number, when.
    NSString *_askedKey;
    NSString *_askedValue;
    NSInteger _askedID;
    NSDate *_askedAt;
    BOOL _unanswered;
}

- (instancetype)init {
    self = [super initWithStyle:UITableViewStyleInsetGrouped];
    if (self != nil) {
        _modes = @[
            @[ @"cool", @"Cool", @"Slowest clocks, least heat" ],
            @[ @"balanced", @"Balanced", @"Clocks at two thirds" ],
            @[ @"fast", @"Fast", @"Android's own clocks" ],
        ];
        _naps = @[
            @[ @"0", @"Off", @"" ], @[ @"2", @"After 2 minutes", @"" ], @[ @"10", @"After 10 minutes", @"" ],
            @[ @"30", @"After 30 minutes", @"" ]
        ];
        self.title = @"Performance";
    }
    return self;
}

- (void)viewDidLoad {
    [super viewDidLoad];
    self.navigationItem.largeTitleDisplayMode = UINavigationItemLargeTitleDisplayModeNever;
    _report = fresh_report();
}

- (void)viewWillAppear:(BOOL)animated {
    [super viewWillAppear:animated];
    __weak typeof(self) weak = self;
    _timer = [NSTimer scheduledTimerWithTimeInterval:2 repeats:YES block:^(NSTimer *timer) {
        (void)timer;
        [weak look];
    }];
    [self look];
}

- (void)viewDidDisappear:(BOOL)animated {
    [super viewDidDisappear:animated];
    [_timer invalidate];
    _timer = nil;
}

- (void)look {
    NSDictionary *report = fresh_report();
    BOOL changed = !(report == _report || [report isEqual:_report]);
    _report = report;
    if (_askedKey != nil || _unanswered) { // a late answer counts too
        if (_askedID != 0 && [number_of(report, @"answered") integerValue] == _askedID) {
            _askedKey = nil;
            _unanswered = NO;
            changed = YES;
        } else if (_askedKey != nil && -_askedAt.timeIntervalSinceNow > kAnswerWithin) {
            _askedKey = nil;
            _unanswered = YES;
            changed = YES;
        }
    }
    if (changed) [self.tableView reloadData];
}

- (void)ask:(NSString *)key value:(NSString *)value {
    _askedID = (NSInteger)([NSDate date].timeIntervalSince1970) % 1000000000;
    NSString *text = [NSString stringWithFormat:@"id=%ld\n%@=%@\n", (long)_askedID, key, value];
    NSError *error = nil;
    if (![text writeToFile:in_run_dir(kRequest) atomically:YES encoding:NSUTF8StringEncoding error:&error]) {
        NSLog(@"OneiOS Keep: cannot write the choice: %@", error);
        _unanswered = YES;
    } else {
        _askedKey = key;
        _askedValue = value;
        _askedAt = [NSDate date];
        _unanswered = NO;
    }
    [self.tableView reloadData];
}

- (NSArray<NSArray *> *)rows:(NSInteger)section { return section == 0 ? _modes : _naps; }

- (NSInteger)numberOfSectionsInTableView:(UITableView *)tableView {
    (void)tableView;
    return 2;
}

- (NSInteger)tableView:(UITableView *)tableView numberOfRowsInSection:(NSInteger)section {
    (void)tableView;
    return (NSInteger)[self rows:section].count;
}

- (NSString *)tableView:(UITableView *)tableView titleForHeaderInSection:(NSInteger)section {
    (void)tableView;
    return section == 0 ? @"Performance" : @"Naps with Screen Off";
}

- (NSString *)tableView:(UITableView *)tableView titleForFooterInSection:(NSInteger)section {
    (void)tableView;
    if (section == 0) {
        if (_unanswered || _report == nil) {
            return @"Android does not answer. Press Action on the module OneiOS Keep in your root app, then come back.";
        }
        return [NSString stringWithFormat:@"The processor runs at %@%% of its top speed at most right now. Heat limits of "
                                          @"OneiOS apply in every mode.",
                                          number_of(_report, @"cpu_percent")];
    }
    NSString *note = text_of(_report, @"note");
    NSString *what = @"With the screen off, iOS is paused for 25 of every 30 seconds until you touch the phone. Alarms and "
                     @"messages can be up to 25 seconds late. Never while the phone charges, sound plays or data is moving.";
    if (_report != nil && ![number_of(_report, @"nap_available") boolValue]) return @"This session cannot be paused.";
    return note.length == 0 ? what : [NSString stringWithFormat:@"%@\n\nThe last nap waited: %@.", what, note];
}

- (UITableViewCell *)tableView:(UITableView *)tableView cellForRowAtIndexPath:(NSIndexPath *)path {
    UITableViewCell *cell = [tableView dequeueReusableCellWithIdentifier:@"choice"];
    if (cell == nil) cell = [[UITableViewCell alloc] initWithStyle:UITableViewCellStyleSubtitle reuseIdentifier:@"choice"];
    NSArray *row = [self rows:path.section][(NSUInteger)path.row];
    NSString *key = path.section == 0 ? @"mode" : @"nap";
    NSString *chosen = path.section == 0 ? text_of(_report, @"mode") : number_of(_report, @"nap_minutes").stringValue;
    BOOL waits = [_askedKey isEqual:key];
    if (waits) chosen = _askedValue;
    BOOL here = _report != nil && [row[0] isEqual:chosen];
    cell.textLabel.text = row[1];
    cell.detailTextLabel.text = row[2];
    cell.detailTextLabel.textColor = UIColor.secondaryLabelColor;
    cell.accessoryView = nil;
    cell.accessoryType = here && !waits ? UITableViewCellAccessoryCheckmark : UITableViewCellAccessoryNone;
    if (here && waits) {
        UIActivityIndicatorView *turning =
            [[UIActivityIndicatorView alloc] initWithActivityIndicatorStyle:UIActivityIndicatorViewStyleMedium];
        [turning startAnimating];
        cell.accessoryView = turning;
    }
    return cell;
}

- (void)tableView:(UITableView *)tableView didSelectRowAtIndexPath:(NSIndexPath *)path {
    [tableView deselectRowAtIndexPath:path animated:YES];
    [self ask:path.section == 0 ? @"mode" : @"nap" value:[self rows:path.section][(NSUInteger)path.row][0]];
}

@end

/// The first navigation controller at or under `controller`, tabs from the left.
static UINavigationController *first_navigation(UIViewController *controller) {
    if ([controller isKindOfClass:[UINavigationController class]]) return (UINavigationController *)controller;
    NSArray<UIViewController *> *children = [controller isKindOfClass:[UITabBarController class]]
                                                ? ((UITabBarController *)controller).viewControllers
                                                : controller.childViewControllers;
    for (UIViewController *child in children) {
        UINavigationController *found = first_navigation(child);
        if (found != nil) return found;
    }
    return nil;
}

static NSString *const kButton = @"org.oneios.keep.performance";

static void attach(void) {
    // A runtime with Performance of its own says so in its telemetry: one of the two is enough.
    if ([read_json(in_run_dir(@"telemetry.json"))[@"perf_mode"] isKindOfClass:[NSDictionary class]]) return;
    for (UIScene *scene in UIApplication.sharedApplication.connectedScenes) {
        if (![scene isKindOfClass:[UIWindowScene class]]) continue;
        for (UIWindow *window in ((UIWindowScene *)scene).windows) {
            UINavigationController *navigation = first_navigation(window.rootViewController);
            UINavigationItem *item = navigation.viewControllers.firstObject.navigationItem;
            if (item == nil) continue;
            BOOL there = NO;
            for (UIBarButtonItem *button in item.rightBarButtonItems) {
                there = there || [button.accessibilityIdentifier isEqual:kButton];
            }
            if (there) continue;
            __weak UINavigationController *weak = navigation;
            UIAction *open = [UIAction actionWithTitle:@"Performance" image:nil identifier:nil handler:^(UIAction *action) {
                (void)action;
                UINavigationController *target = weak;
                if (![target.topViewController isKindOfClass:[OneiOSKeepController class]]) {
                    [target pushViewController:[[OneiOSKeepController alloc] init] animated:YES];
                }
            }];
            UIBarButtonItem *button = [[UIBarButtonItem alloc] initWithPrimaryAction:open];
            button.accessibilityIdentifier = kButton;
            item.rightBarButtonItems = [(item.rightBarButtonItems ?: @[]) arrayByAddingObject:button];
            NSLog(@"OneiOS Keep: the button is in %@", NSStringFromClass([navigation.viewControllers.firstObject class]));
        }
    }
}

__attribute__((constructor)) static void begin(void) {
    if (![NSBundle.mainBundle.bundleIdentifier isEqual:@"org.oneios.ControlCenter"]) return;
    for (NSNotificationName name in @[ UISceneDidActivateNotification, UIApplicationDidBecomeActiveNotification ]) {
        [NSNotificationCenter.defaultCenter addObserverForName:name
                                                        object:nil
                                                         queue:NSOperationQueue.mainQueue
                                                    usingBlock:^(NSNotification *note) {
                                                        (void)note;
                                                        attach();
                                                    }];
    }
}
