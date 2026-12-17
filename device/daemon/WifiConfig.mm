#import "WifiConfig.h"
#import "Paths.h"

#import <sys/stat.h>
#import <unistd.h>
#import <errno.h>
#import <string.h>

// The settings live under the prefix at /var/lib/ioscpy. Not /etc: on iOS that
// is the read-only System volume, and a write there fails with EROFS no matter
// who we run as. The prefix's own /var is a symlink into the writable data
// volume on every layout (rootless, rootful, roothide), so this is the first
// place that is reliably writable and still namespaced to the bootstrap.
static NSString *configDirectory(void) {
    return IOSPYPath(@"/var/lib/ioscpy");
}

NSString *IOSPYWifiConfigPath(void) {
    return [configDirectory() stringByAppendingPathComponent:@"wifi.plist"];
}

static NSMutableDictionary *readConfig(void) {
    return [[NSMutableDictionary alloc] initWithContentsOfFile:IOSPYWifiConfigPath()] ?: [NSMutableDictionary dictionary];
}

static BOOL writeConfig(NSDictionary *config) {
    NSString *dir = configDirectory();
    NSFileManager *fm = [NSFileManager defaultManager];
    if (![fm fileExistsAtPath:dir]) {
        NSError *mkErr = nil;
        if (![fm createDirectoryAtPath:dir withIntermediateDirectories:YES attributes:nil error:&mkErr]) {
            NSLog(@"[ioscpyd] couldn't create %@: %@", dir, mkErr.localizedDescription);
            return NO;
        }
        chmod(dir.fileSystemRepresentation, 0755);
    }
    // Write through the dictionary, then tighten the mode: the pairing code is
    // the only secret the daemon keeps, and it should not be world readable.
    NSError *writeErr = nil;
    if (![config writeToFile:IOSPYWifiConfigPath() atomically:YES]) {
        // -writeToFile:atomically: gives no error out-param, so ask the file
        // system directly for the reason instead of failing silently.
        writeErr = [NSError errorWithDomain:NSPOSIXErrorDomain
                                      code:errno
                                  userInfo:@{NSLocalizedDescriptionKey:
                                                 [NSString stringWithUTF8String:strerror(errno)]}];
    }
    if (writeErr) {
        NSLog(@"[ioscpyd] couldn't write %@: %@", IOSPYWifiConfigPath(), writeErr.localizedDescription);
        return NO;
    }
    chmod(IOSPYWifiConfigPath().fileSystemRepresentation, 0600);
    return YES;
}

BOOL IOSPYWifiEnabled(void) {
    NSDictionary *config = readConfig();
    id value = config[@"enabled"];
    if ([value isKindOfClass:[NSNumber class]]) {
        return [value boolValue];
    }
    return NO; // off unless asked for, same as before Wi-Fi existed
}

BOOL IOSPYWifiSetEnabled(BOOL enabled) {
    NSMutableDictionary *config = readConfig();
    config[@"enabled"] = @(enabled);
    return writeConfig(config);
}

static NSString *randomCode(void) {
    uint8_t bytes[8];
    arc4random_buf(bytes, sizeof(bytes));
    NSMutableString *hex = [NSMutableString stringWithCapacity:sizeof(bytes) * 2];
    for (size_t i = 0; i < sizeof(bytes); i++) {
        [hex appendFormat:@"%02x", bytes[i]];
    }
    return hex;
}

NSString *IOSPYWifiPairingCode(void) {
    NSMutableDictionary *config = readConfig();
    NSString *code = config[@"pairing_code"];
    // Same rule that IOSPYWifiSetPairingCode applies. A stricter check here would
    // treat a hand-set code as missing and quietly overwrite it with a random one,
    // which is exactly what made `wifi set` look like it worked and then not.
    if (IOSPYWifiPairingCodeIsValid(code)) {
        return code;
    }
    code = randomCode();
    config[@"pairing_code"] = code;
    if (!writeConfig(config)) {
        // The file is read-only (an odd prefix, a full volume). Fall back to an
        // in-memory code so the session still works; a restart invalidates it.
        NSLog(@"[ioscpyd] couldn't persist the pairing code: %s", strerror(errno));
    }
    return code;
}

NSString *IOSPYWifiRotatePairingCode(void) {
    NSMutableDictionary *config = readConfig();
    NSString *code = randomCode();
    config[@"pairing_code"] = code;
    return writeConfig(config) ? code : nil;
}

BOOL IOSPYWifiPairingCodeIsValid(NSString *code) {
    if (![code isKindOfClass:[NSString class]]) {
        return NO;
    }
    // Any text: the code is compared as a string, so hex buys nothing. The only
    // rule is a length floor, because a very short code is guessable.
    NSString *trimmed = [code stringByTrimmingCharactersInSet:
                             [NSCharacterSet whitespaceAndNewlineCharacterSet]];
    return trimmed.length >= 4 && trimmed.length <= 128;
}

NSString *IOSPYWifiSetPairingCode(NSString *code) {
    if (!IOSPYWifiPairingCodeIsValid(code)) {
        return nil;
    }
    NSMutableDictionary *config = readConfig();
    // Kept as typed (only trimmed): a phrase is easier to read back on the device,
    // and there is nothing to normalise when the comparison is exact.
    NSString *normalised = [code stringByTrimmingCharactersInSet:
                                [NSCharacterSet whitespaceAndNewlineCharacterSet]];
    config[@"pairing_code"] = normalised;
    return writeConfig(config) ? normalised : nil;
}

BOOL IOSPYConstantTimeEqual(NSString *a, NSString *b) {
    if (!a || !b) {
        return NO;
    }
    NSData *da = [a dataUsingEncoding:NSUTF8StringEncoding];
    NSData *db = [b dataUsingEncoding:NSUTF8StringEncoding];
    if (da.length != db.length) {
        return NO;
    }
    const uint8_t *pa = (const uint8_t *)da.bytes;
    const uint8_t *pb = (const uint8_t *)db.bytes;
    uint8_t diff = 0;
    for (NSUInteger i = 0; i < da.length; i++) {
        diff |= (uint8_t)(pa[i] ^ pb[i]);
    }
    return diff == 0;
}
