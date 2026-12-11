// ioscpyctl: small on-device helper for status, diagnostics, and the privileged
// maintenance actions the Settings pane and the host driver rely on.

#import <Foundation/Foundation.h>
#import <sys/socket.h>
#import <netinet/in.h>
#import <arpa/inet.h>
#import <unistd.h>
#import <spawn.h>
#import <sys/wait.h>
#import <errno.h>

#import "Protocol.h"
#import "Detect.h"
#import "Paths.h"
#import "WifiConfig.h"
#import "DaemonClient.h"

extern char **environ;

static void printDeviceInfo(void) {
    printf("model       %s\n", IOSPYDeviceModel().UTF8String);
    printf("ios         %s\n", IOSPYSystemVersion().UTF8String);
    printf("jailbreak   %s\n", IOSPYLayoutName(IOSPYDetectLayout()).UTF8String);
    NSString *prefix = IOSPYJBPrefix();
    printf("prefix      %s\n", prefix.length ? prefix.UTF8String : "/");
    printf("injection   %s\n", IOSPYInjectionFramework().UTF8String);
}

static int cmdStatus(void) {
    printDeviceInfo();
    NSString *why = nil;
    IOSPYDaemonStatus *status = IOSPYDaemonFetchStatus(&why);
    if (status) {
        printf("daemon      running (version %s, protocol %ld)\n",
               status.daemonVersion.UTF8String, (long)status.protocolVersion);
    } else {
        printf("daemon      %s\n", why.UTF8String ?: "not reachable");
    }
    BOOL hook = [[NSFileManager defaultManager]
        fileExistsAtPath:IOSPYPath(@"/Library/MobileSubstrate/DynamicLibraries/ioscpyhook.dylib")];
    printf("tweak       %s\n", hook ? "installed" : "missing");
    BOOL saved = IOSPYWifiEnabled();
    if (!saved) {
        printf("wifi        disabled (USB only)\n");
    } else if (status && !status.wifiListening) {
        // Saved but not live: the daemon started before the switch was flipped, so
        // say that instead of claiming it is listening.
        printf("wifi        saved, but this daemon isn't listening (restart it)\n");
        printf("pairing     %s\n", IOSPYWifiPairingCode().UTF8String);
    } else {
        printf("wifi        enabled (listening on [::]:%u)\n", IOSPY_DEFAULT_PORT);
        printf("pairing     %s\n", IOSPYWifiPairingCode().UTF8String);
    }
    return status ? 0 : 1;
}

static int cmdCapabilities(void) {
    NSString *why = nil;
    int fd = IOSPYDaemonConnect(&why);
    if (fd < 0) {
        fprintf(stderr, "%s\n", why.UTF8String ?: "daemon not reachable");
        return 1;
    }
    if (!IOSPYWriteFrame(fd, IOSPYMsgCapabilitiesRequest, IOSPY_CHANNEL_CONTROL, 0, nil)) {
        close(fd);
        fprintf(stderr, "couldn't ask the daemon\n");
        return 1;
    }
    int rc = 1;
    for (int i = 0; i < 16; i++) {
        IOSPYFrameHeader hdr;
        NSData *payload = nil;
        if (!IOSPYReadFrame(fd, &hdr, &payload)) {
            break;
        }
        if (hdr.type != IOSPYMsgCapabilitiesResponse) {
            continue;
        }
        id object = [NSJSONSerialization JSONObjectWithData:payload options:0 error:nil];
        NSData *pretty = [NSJSONSerialization dataWithJSONObject:object
                                                         options:NSJSONWritingPrettyPrinted
                                                           error:nil];
        fwrite(pretty.bytes, 1, pretty.length, stdout);
        printf("\n");
        rc = 0;
        break;
    }
    close(fd);
    return rc;
}

// Run a shell command (system() isn't available on iOS). PATH points at the
// prefix bins so tools like launchctl, tar, and chmod resolve under any layout.
static int runShell(NSString *command) {
    NSString *prefix = IOSPYJBPrefix();
    NSString *wrapped = [NSString stringWithFormat:
        @"export PATH=%@/usr/bin:%@/bin:%@/usr/sbin:%@/sbin:/usr/bin:/bin:/usr/sbin:/sbin; %@",
        prefix, prefix, prefix, prefix, command];

    NSString *sh = IOSPYPath(@"/bin/sh");
    const char *argv[] = {sh.UTF8String, "-c", wrapped.UTF8String, NULL};
    pid_t pid = 0;
    int rc = posix_spawn(&pid, sh.UTF8String, NULL, NULL, (char *const *)argv, environ);
    if (rc != 0) {
        return 1;
    }
    int status = 0;
    pid_t waited;
    do {
        waited = waitpid(pid, &status, 0);
    } while (waited < 0 && errno == EINTR);
    if (waited != pid) {
        return 1; // never reaped the child, don't claim success
    }
    return (WIFEXITED(status) && WEXITSTATUS(status) == 0) ? 0 : 1;
}

// Restart the daemon through launchd. Note that the Wi-Fi toggle does not go
// through here: it asks the running daemon to open or close its listener, because
// spawning processes is not reliable on every jailbreak and a transport change
// does not need a new process.
static int cmdRestartDaemon(void) {
    NSString *plist = IOSPYPath(@"/Library/LaunchDaemons/com.ioscpy.daemon.plist");
    NSString *cmd = [NSString stringWithFormat:
        @"launchctl kickstart -k system/com.ioscpy.daemon 2>/dev/null || launchctl bootstrap system %@",
        plist];
    return runShell(cmd);
}

// Open or close the daemon's network listener over its own control socket.
//
// This is deliberately not implemented by restarting the daemon: spawning
// processes (`posix_spawn`, `system`, a shell) does not work reliably on every
// jailbreak, which is exactly how "wifi on" could silently do nothing. The daemon
// can open and close its listener while it runs, so ask it to.
static int cmdWifi(NSString *argument) {
    // `set <code>` carries a value, so split it off before the verb switch.
    NSString *setValue = nil;
    if ([argument.lowercaseString hasPrefix:@"set "]) {
        setValue = [argument substringFromIndex:4];
        argument = @"set";
    }
    if (!argument) {
        printf("wifi        %s\n", IOSPYWifiEnabled() ? "enabled" : "disabled");
        if (IOSPYWifiEnabled()) {
            printf("pairing     %s\n", IOSPYWifiPairingCode().UTF8String);
        }
        printf("usage: ioscpyctl wifi on|off|pair|rotate-pair|set <code>\n");
        return 0;
    }
    NSString *verb = argument.lowercaseString;
    if ([verb isEqualToString:@"on"] || [verb isEqualToString:@"enable"]) {
        NSString *why = nil;
        if (!IOSPYDaemonApplyWifiEnabled(YES, &why)) {
            fprintf(stderr, "%s\n", why.UTF8String ?: "couldn't enable Wi-Fi");
            return 1;
        }
        printf("wifi        enabled (listening on [::]:%u)\n", IOSPY_DEFAULT_PORT);
        printf("pairing     %s\n", IOSPYWifiPairingCode().UTF8String);
        return 0;
    }
    if ([verb isEqualToString:@"off"] || [verb isEqualToString:@"disable"]) {
        NSString *why = nil;
        if (!IOSPYDaemonApplyWifiEnabled(NO, &why)) {
            fprintf(stderr, "%s\n", why.UTF8String ?: "couldn't disable Wi-Fi");
            return 1;
        }
        printf("wifi        disabled (USB only)\n");
        return 0;
    }
    if ([verb isEqualToString:@"pair"] || [verb isEqualToString:@"pairing"]) {
        if (!IOSPYWifiEnabled()) {
            fprintf(stderr, "wifi is off; run `ioscpyctl wifi on` first\n");
            return 1;
        }
        printf("%s\n", IOSPYWifiPairingCode().UTF8String);
        return 0;
    }
    if ([verb isEqualToString:@"rotate-pair"] || [verb isEqualToString:@"new-pair"]) {
        NSString *code = IOSPYWifiRotatePairingCode();
        if (!code) {
            fprintf(stderr, "couldn't write the pairing code\n");
            return 1;
        }
        printf("%s\n", code.UTF8String);
        return 0;
    }
    if ([verb isEqualToString:@"set"]) {
        // Chosen by hand instead of read off the device. Goes through the daemon
        // because the config file is root-only and this may be run by `mobile`.
        NSString *code = [setValue stringByTrimmingCharactersInSet:
                              [NSCharacterSet whitespaceAndNewlineCharacterSet]];
        if (!code.length) {
            fprintf(stderr, "usage: ioscpyctl wifi set <code>\n");
            return 2;
        }
        NSString *why = nil;
        NSString *stored = IOSPYDaemonSetPairingCode(code, &why);
        if (!stored) {
            fprintf(stderr, "%s\n", why.UTF8String ?: "couldn't set the pairing code");
            return 1;
        }
        printf("%s\n", stored.UTF8String);
        return 0;
    }
    fprintf(stderr, "unknown wifi action: %s\n", argument.UTF8String);
    return 2;
}

static int cmdReloadHooks(void) {
    return runShell(@"sbreload 2>/dev/null || killall -9 SpringBoard");
}

static int cmdRepairPermissions(void) {
    NSString *cmd = [NSString stringWithFormat:
        @"chmod 755 %@ %@ 2>/dev/null; chown root:wheel %@ %@ 2>/dev/null",
        IOSPYPath(@"/usr/bin/ioscpyd"), IOSPYPath(@"/usr/bin/ioscpyctl"),
        IOSPYPath(@"/usr/bin/ioscpyd"), IOSPYPath(@"/usr/bin/ioscpyctl")];
    return runShell(cmd);
}

static int cmdExportDiagnostics(void) {
    NSString *log = IOSPYPath(@"/var/log/ioscpy");
    NSString *out = @"/tmp/ioscpy-diagnostics.tar.gz";
    NSString *cmd = [NSString stringWithFormat:@"tar czf %@ %@ 2>/dev/null", out, log];
    int rc = runShell(cmd);
    if (rc == 0) {
        printf("%s\n", out.UTF8String);
    }
    return rc;
}

static void usage(void) {
    printf("usage: ioscpyctl <command>\n");
    printf("  status              device + daemon + tweak summary\n");
    printf("  capabilities        capability map reported by the daemon\n");
    printf("  print-device-info   jailbreak layout and device facts\n");
    printf("  restart-daemon      reload ioscpyd through launchd\n");
    printf("  reload-hooks        respring to reload the tweak\n");
    printf("  repair-permissions  fix exec bits / ownership\n");
    printf("  export-diagnostics  bundle logs into /tmp\n");
    printf("  wifi [on|off|pair|rotate-pair|set <code>]  Wi-Fi transport and pairing code\n");
}

int main(int argc, char *argv[]) {
    @autoreleasepool {
        if (argc < 2) {
            usage();
            return 2;
        }
        NSString *cmd = [NSString stringWithUTF8String:argv[1]];
        // Join the remaining words: most subcommands take one, but `wifi set <code>`
        // needs the value too, and splitting here keeps the subcommand parsers
        // simple.
        NSMutableArray<NSString *> *rest = [NSMutableArray array];
        for (int i = 2; i < argc; i++) {
            [rest addObject:[NSString stringWithUTF8String:argv[i]]];
        }
        NSString *argument = rest.count ? [rest componentsJoinedByString:@" "] : nil;
        if ([cmd isEqualToString:@"status"]) {
            return cmdStatus();
        } else if ([cmd isEqualToString:@"capabilities"]) {
            return cmdCapabilities();
        } else if ([cmd isEqualToString:@"print-device-info"]) {
            printDeviceInfo();
            return 0;
        } else if ([cmd isEqualToString:@"restart-daemon"]) {
            return cmdRestartDaemon();
        } else if ([cmd isEqualToString:@"reload-hooks"]) {
            return cmdReloadHooks();
        } else if ([cmd isEqualToString:@"repair-permissions"]) {
            return cmdRepairPermissions();
        } else if ([cmd isEqualToString:@"wifi"]) {
            return cmdWifi(argument);
        } else if ([cmd isEqualToString:@"export-diagnostics"]) {
            return cmdExportDiagnostics();
        }
        usage();
        return 2;
    }
}
