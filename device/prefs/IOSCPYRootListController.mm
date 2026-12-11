#import <UIKit/UIKit.h>

#import "IOSCPYRootListController.h"
#import "PreferencesHeaders.h"
#import "DaemonClient.h"
#import "Localization.h"

// Settings > ioscpy.
//
// The Wi-Fi switch is the reason this pane exists: turning the daemon's network
// listener on or off should not require an SSH client and a shell command.
//
// Everything shown here is read back from the daemon over its own control socket,
// using the same handshake a host uses. That means the pane needs no privileges of
// its own, keeps no second copy of the state, and can't drift from what the daemon
// is actually doing. The only value it keeps locally is the daemon's reply for the
// current reload.

static NSString *const kWifiEnabledKey = @"wifiEnabled";
static NSString *const kWifiStateKey = @"wifiState";
static NSString *const kPairingCodeKey = @"pairingCode";
static NSString *const kRotateButtonKey = @"rotatePairing";
static NSString *const kEnterCodeKey = @"enterPairingCode";
static NSString *const kDaemonKey = @"daemon";
static NSString *const kDeviceKey = @"device";
static NSString *const kTweakKey = @"tweak";
static NSString *const kStatusNoteKey = @"statusNote";  // identifier of the note's group

@implementation IOSCPYRootListController {
    // Refreshing means a socket round trip, so it runs off the main thread and the
    // pane is only touched once the answer is in.
    BOOL _reloading;
}

#pragma mark - Specifiers

- (NSArray *)specifiers {
    if (!_specifiers) {
        NSMutableArray *specs = [NSMutableArray array];

        // --- Wi-Fi ---
        [specs addObject:[self groupWithTitle:IOSCPYLocalized(@"WIFI_SECTION")
                                         note:IOSCPYLocalized(@"WIFI_FOOTER")]];

        PSSpecifier *wifi = [PSSpecifier preferenceSpecifierNamed:IOSCPYLocalized(@"ENABLE_WIFI")
                                                           target:self
                                                              set:@selector(setWifiFrom:specifier:)
                                                              get:@selector(readWifiFor:)
                                                           detail:nil
                                                             cell:IOSPYCellSwitch
                                                             edit:nil];
        wifi.identifier = kWifiEnabledKey;
        [specs addObject:wifi];

        PSSpecifier *state = [PSSpecifier preferenceSpecifierNamed:IOSCPYLocalized(@"STATUS")
                                                             target:self
                                                                set:nil
                                                                get:@selector(readWifiStateFor:)
                                                             detail:nil
                                                               cell:IOSPYCellTitleValue
                                                               edit:nil];
        state.identifier = kWifiStateKey;
        [specs addObject:state];

        PSSpecifier *code = [PSSpecifier preferenceSpecifierNamed:IOSCPYLocalized(@"PAIRING_CODE")
                                                           target:self
                                                              set:nil
                                                              get:@selector(readPairingCodeFor:)
                                                           detail:nil
                                                             cell:IOSPYCellTitleValue
                                                             edit:nil];
        code.identifier = kPairingCodeKey;
        [specs addObject:code];

        PSSpecifier *rotate = [PSSpecifier preferenceSpecifierNamed:IOSCPYLocalized(@"NEW_PAIRING_CODE")
                                                             target:self
                                                                set:@selector(rotatePairingCode:)
                                                                get:nil
                                                             detail:nil
                                                               cell:IOSPYCellButton
                                                               edit:nil];
        rotate.identifier = kRotateButtonKey;
        // PSButtonCell dispatches through this key on the specifier; `set:` above is
        // only the convention for it. Setting both means the tap works whichever way
        // the framework routes it.
        [rotate setProperty:@"rotatePairingCode:" forKey:@"action"];
        [rotate setProperty:self forKey:@"target"];
        [specs addObject:rotate];

        PSSpecifier *enter = [PSSpecifier preferenceSpecifierNamed:IOSCPYLocalized(@"ENTER_PAIRING_CODE")
                                                            target:self
                                                               set:@selector(enterPairingCode:)
                                                               get:nil
                                                            detail:nil
                                                              cell:IOSPYCellButton
                                                              edit:nil];
        enter.identifier = kEnterCodeKey;
        [enter setProperty:@"enterPairingCode:" forKey:@"action"];
        [enter setProperty:self forKey:@"target"];
        [specs addObject:enter];

        // --- Connection ---
        [specs addObject:[self groupWithTitle:IOSCPYLocalized(@"CONNECTION_SECTION") note:nil]];
        [specs addObject:[self infoRow:IOSCPYLocalized(@"DAEMON") key:kDaemonKey getter:@selector(readDaemonFor:)]];
        [specs addObject:[self infoRow:IOSCPYLocalized(@"DEVICE") key:kDeviceKey getter:@selector(readDeviceFor:)]];
        [specs addObject:[self infoRow:IOSCPYLocalized(@"TWEAK") key:kTweakKey getter:@selector(readTweakFor:)]];

        // The note goes in a group footer: it is an explanation, and a footer is
        // where Preferences puts those. As a cell it needed a title it doesn't have.
        PSSpecifier *note = [self groupWithTitle:nil note:self.statusNote];
        note.identifier = kStatusNoteKey;
        [specs addObject:note];

        _specifiers = specs;
    }
    return _specifiers;
}

- (PSSpecifier *)groupWithTitle:(NSString *)title note:(NSString *)note {
    // A nil/empty title makes a headerless group, which is the clean way to attach
    // a footer to nothing but text.
    PSSpecifier *group = [PSSpecifier groupSpecifierWithName:title ?: @""];
    if (note.length) {
        [group setProperty:note forKey:@"footerText"];
    }
    return group;
}

- (PSSpecifier *)infoRow:(NSString *)title key:(NSString *)key getter:(SEL)getter {
    PSSpecifier *spec = [PSSpecifier preferenceSpecifierNamed:title
                                                       target:self
                                                          set:nil
                                                          get:getter
                                                       detail:nil
                                                         cell:IOSPYCellTitleValue
                                                         edit:nil];
    spec.identifier = key;
    return spec;
}

#pragma mark - Getters

- (id)readWifiFor:(PSSpecifier *)spec {
    return @(self.wifiEnabled);
}

- (id)readWifiStateFor:(PSSpecifier *)spec {
    if (!self.daemonReachable) {
        return IOSCPYLocalized(@"STATUS_DAEMON_DOWN");
    }
    if (!self.wifiEnabled) {
        return IOSCPYLocalized(@"STATUS_OFF");
    }
    // The switch is the saved intent; the listener is the live truth. Showing the
    // mismatch is the only way a stale setting is ever noticed.
    return self.wifiListening ? IOSCPYLocalized(@"STATUS_LISTENING")
                              : IOSCPYLocalized(@"STATUS_SAVED_ONLY");
}

- (id)readPairingCodeFor:(PSSpecifier *)spec {
    return self.pairingCode.length ? self.pairingCode : IOSCPYLocalized(@"VALUE_PLACEHOLDER");
}

- (id)readDaemonFor:(PSSpecifier *)spec {
    return self.daemonText ?: IOSCPYLocalized(@"VALUE_PLACEHOLDER");
}

- (id)readDeviceFor:(PSSpecifier *)spec {
    return self.deviceText ?: IOSCPYLocalized(@"VALUE_PLACEHOLDER");
}

- (id)readTweakFor:(PSSpecifier *)spec {
    return self.tweakText ?: IOSCPYLocalized(@"VALUE_PLACEHOLDER");
}

#pragma mark - Actions

- (void)setWifiFrom:(id)value specifier:(PSSpecifier *)spec {
    BOOL enabled = [value boolValue];
    NSString *why = nil;
    BOOL ok = IOSPYDaemonApplyWifiEnabled(enabled, &why);

    // Whether it worked or not, re-read the truth from the daemon. The switch must
    // reflect what the daemon actually did, never what was asked for: if the request
    // failed, leaving it flipped claims a change that never happened, which is
    // exactly how this looked like "it turns itself off again".
    if (!ok) {
        [self showFailure:[self failureText:IOSCPYLocalized(@"ERROR_SET_WIFI") detail:why]];
    }
    self.statusNote = ok && enabled ? IOSCPYLocalized(@"NOTE_WIFI_ON") : nil;
    [self applyStatus:IOSPYDaemonFetchStatus(NULL) error:nil];
    [self reloadSpecifier:spec];
}

- (void)rotatePairingCode:(PSSpecifier *)spec {
    NSString *why = nil;
    NSString *code = IOSPYDaemonRotatePairingCode(&why);
    if (!code) {
        // Say so loudly. A button that appears to do nothing is indistinguishable
        // from a button that isn't wired up, which is exactly what made this look
        // broken before.
        [self showFailure:[self failureText:IOSCPYLocalized(@"ERROR_ROTATE_CODE") detail:why]];
        return;
    }
    self.pairingCode = code;
    // Rotating invalidates every host, so say that plainly rather than leaving
    // someone to wonder why their Mac stopped connecting.
    self.statusNote = IOSCPYLocalized(@"NOTE_CODE_ROTATED");
    [self refreshState];
    [self reloadSpecifierID:kPairingCodeKey];
}

/// Let the code be typed in instead of read off the device, so pairing works
/// without SSH or a screenshot. The daemon validates and stores it; the pane only
/// collects the text, which keeps the root-owned file out of reach of `mobile`.
- (void)enterPairingCode:(PSSpecifier *)spec {
    UIAlertController *alert = [UIAlertController
        alertControllerWithTitle:IOSCPYLocalized(@"ENTER_PAIRING_CODE_TITLE")
                         message:IOSCPYLocalized(@"ENTER_PAIRING_CODE_MESSAGE")
                  preferredStyle:UIAlertControllerStyleAlert];

    [alert addTextFieldWithConfigurationHandler:^(UITextField *field) {
        field.placeholder = IOSCPYLocalized(@"ENTER_PAIRING_CODE_PLACEHOLDER");
        field.autocapitalizationType = UITextAutocapitalizationTypeNone;
        field.autocorrectionType = UITextAutocorrectionTypeNo;
        field.spellCheckingType = UITextSpellCheckingTypeNo;
        field.secureTextEntry = NO; // it is not a password, and hiding it makes typos
        field.font = [UIFont monospacedSystemFontOfSize:16 weight:UIFontWeightRegular];
        field.clearButtonMode = UITextFieldViewModeWhileEditing;
    }];

    __weak typeof(self) weakSelf = self;
    [alert addAction:[UIAlertAction actionWithTitle:IOSCPYLocalized(@"ALERT_CANCEL")
                                              style:UIAlertActionStyleCancel
                                            handler:nil]];
    [alert addAction:[UIAlertAction actionWithTitle:IOSCPYLocalized(@"ALERT_SAVE")
                                              style:UIAlertActionStyleDefault
                                            handler:^(UIAlertAction *action) {
        UITextField *field = alert.textFields.firstObject;
        NSString *typed = [field.text stringByTrimmingCharactersInSet:
                               [NSCharacterSet whitespaceAndNewlineCharacterSet]];
        [weakSelf commitEnteredPairingCode:typed];
    }]];
    [self presentViewController:alert animated:YES completion:nil];
}

- (void)commitEnteredPairingCode:(NSString *)code {
    if (!code.length) {
        [self showFailure:IOSCPYLocalized(@"ERROR_EMPTY_CODE")];
        return;
    }
    // The daemon owns validation, so the same rules apply here as to `ioscpyctl
    // wifi set`; no second copy of the rules to drift.
    NSString *why = nil;
    NSString *stored = IOSPYDaemonSetPairingCode(code, &why);
    if (!stored) {
        [self showFailure:[self failureText:IOSCPYLocalized(@"ERROR_SET_CODE") detail:why]];
        return;
    }
    self.pairingCode = stored;
    self.statusNote = IOSCPYLocalized(@"NOTE_CODE_SET");
    [self refreshState];
    [self reloadSpecifierID:kPairingCodeKey];
}

// Build the alert body: what failed (localized), then the daemon's own words. The
// daemon's diagnostics are English on purpose, so they are quoted rather than
// pretended to be translated.
- (NSString *)failureText:(NSString *)what detail:(NSString *)detail {
    if (!detail.length) {
        return what;
    }
    return [NSString stringWithFormat:@"%@\n\n%@\n%@",
                                      what,
                                      IOSCPYLocalized(@"ERROR_DETAIL"),
                                      detail];
}

- (void)showFailure:(NSString *)message {
    UIAlertController *alert = [UIAlertController alertControllerWithTitle:IOSCPYLocalized(@"ALERT_TITLE")
                                                                  message:message
                                                           preferredStyle:UIAlertControllerStyleAlert];
    [alert addAction:[UIAlertAction actionWithTitle:IOSCPYLocalized(@"ALERT_OK")
                                              style:UIAlertActionStyleDefault
                                            handler:nil]];
    [self presentViewController:alert animated:YES completion:nil];
}

#pragma mark - State

- (void)refreshState {
    if (_reloading) {
        return;
    }
    _reloading = YES;
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        NSString *why = nil;
        IOSPYDaemonStatus *status = IOSPYDaemonFetchStatus(&why);
        dispatch_async(dispatch_get_main_queue(), ^{
            self->_reloading = NO;
            [self applyStatus:status error:why];
        });
    });
}

- (void)applyStatus:(IOSPYDaemonStatus *)status error:(NSString *)why {
    if (!status) {
        self.daemonReachable = NO;
        self.daemonText = IOSCPYLocalized(@"STATUS_DAEMON_DOWN");
        // The saved switch value still matters: it is what a respring or a
        // reinstall will pick up, so don't blank it out just because the daemon is
        // down.
        if (why.length) {
            self.statusNote = why;
        }
        for (NSString *identifier in @[ kWifiStateKey, kDaemonKey, kStatusNoteKey ]) {
            [self reloadSpecifierID:identifier];
        }
        return;
    }
    self.daemonReachable = YES;
    self.wifiEnabled = status.wifiEnabled;
    self.wifiListening = status.wifiListening;
    self.pairingCode = status.pairingCode;
    self.tweakConnected = status.tweakConnected;
    self.daemonText = status.daemonVersion.length
                          ? IOSCPYLocalizedFormat(@"DAEMON_WITH_PROTOCOL", status.daemonVersion,
                                                  (long)status.protocolVersion)
                          : IOSCPYLocalized(@"DAEMON_RUNNING");
    self.deviceText = status.jailbreakLayout.length
                          ? IOSCPYLocalizedFormat(
                                @"DEVICE_WITH_INJECTION", status.jailbreakLayout,
                                status.injectionFramework.length
                                    ? status.injectionFramework
                                    : IOSCPYLocalized(@"INJECTION_UNKNOWN"))
                          : IOSCPYLocalized(@"DEVICE_UNKNOWN");
    self.tweakText = status.tweakConnected ? IOSCPYLocalized(@"TWEAK_LOADED")
                                            : IOSCPYLocalized(@"TWEAK_MISSING");
    self.statusNote = nil;
    if (!status.wifiEnabled) {
        self.statusNote = IOSCPYLocalized(@"NOTE_WIFI_OFF");
    } else if (!status.wifiListening) {
        self.statusNote = IOSCPYLocalized(@"NOTE_WIFI_SAVED_ONLY");
    }
    for (NSString *identifier in @[ kWifiEnabledKey, kWifiStateKey, kPairingCodeKey,
                                    kDaemonKey, kDeviceKey, kTweakKey, kStatusNoteKey ]) {
        [self reloadSpecifierID:identifier];
    }
}

- (void)reloadSpecifierID:(NSString *)identifier {
    PSSpecifier *spec = [self specifierForID:identifier];
    if (spec) {
        [self reloadSpecifier:spec];
    }
}

#pragma mark - Row selection

- (void)tableView:(UITableView *)tableView didSelectRowAtIndexPath:(NSIndexPath *)indexPath {
    [tableView deselectRowAtIndexPath:indexPath animated:YES];
    PSSpecifier *spec = nil;
    if ([self respondsToSelector:@selector(specifierAtIndexPath:)]) {
        spec = [self specifierAtIndexPath:indexPath];
    }
    // Only the button row acts here. Everything else is informational, and the
    // switch handles itself.
    if ([spec.identifier isEqualToString:kEnterCodeKey]) {
        [self enterPairingCode:spec];
        return;
    }
    if ([spec.identifier isEqualToString:kRotateButtonKey]) {
        [self rotatePairingCode:spec];
        return;
    }
    [super tableView:tableView didSelectRowAtIndexPath:indexPath];
}

#pragma mark - Lifecycle

- (void)viewDidLoad {
    [super viewDidLoad];
    self.title = IOSCPYLocalized(@"PANE_TITLE");
}

- (void)viewWillAppear:(BOOL)animated {
    [super viewWillAppear:animated];
    // The daemon's state can change while this pane is off screen (a host
    // connecting, a source toggle elsewhere), so read it fresh every time instead
    // of trusting whatever was cached when the pane was built.
    [self refreshState];
}

@end
