// Localization for the Settings pane.
//
// Standard iOS mechanism: NSLocalizedString reads Localizable.strings from the
// matching *.lproj inside this bundle, so the language follows the system setting
// with no code of our own. The bundle's own `en.lproj` is the development language,
// which is also the fallback when a translation is missing a key.

#import <Foundation/Foundation.h>

#ifdef __cplusplus
extern "C" {
#endif

// Look up `key` in this bundle. Use a symbolic key (never English prose) so a
// wording change in one language can't break the others; the keys are declared in
// Localizable.strings.
//
// Falls back to the English table, then to the key, so a translation that misses a
// key shows readable English instead of a raw identifier like `STATUS_LISTENING`.
static inline NSString *IOSCPYLocalized(NSString *key) {
    // Explicitly this bundle, not the Settings app's: NSLocalizedString from a
    // preference bundle otherwise resolves against the host app's strings table.
    NSBundle *bundle = [NSBundle bundleForClass:NSClassFromString(@"IOSCPYRootListController")];
    NSString *value = [bundle localizedStringForKey:key value:nil table:@"Localizable"];
    // A miss returns the key itself (that is what a nil `value:` means), so compare
    // against the key rather than checking for an empty string.
    if (value.length && ![value isEqualToString:key]) {
        return value;
    }
    NSBundle *english =
        [NSBundle bundleWithPath:[bundle pathForResource:@"en" ofType:@"lproj"]];
    value = [english localizedStringForKey:key value:nil table:@"Localizable"];
    if (value.length && ![value isEqualToString:key]) {
        return value;
    }
    return key;
}

// Same, with format arguments.
static inline NSString *IOSCPYLocalizedFormat(NSString *key, ...) {
    NSString *format = IOSCPYLocalized(key);
    va_list args;
    va_start(args, key);
    NSString *result = [[NSString alloc] initWithFormat:format arguments:args];
    va_end(args);
    return result;
}

#ifdef __cplusplus
}
#endif
