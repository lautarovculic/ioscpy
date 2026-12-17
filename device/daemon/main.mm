#import <Foundation/Foundation.h>
#import <signal.h>

#import "ControlServer.h"
#import "FrameIngest.h"
#import "Protocol.h"
#import "WifiConfig.h"

static void printWifiStatus(void) {
    printf("wifi        %s\n", IOSPYWifiEnabled() ? "enabled (listening on [::]:27183)" : "disabled (USB only)");
    if (IOSPYWifiEnabled()) {
        printf("pairing     %s\n", IOSPYWifiPairingCode().UTF8String);
    }
}

int main(int argc, char *argv[]) {
    @autoreleasepool {
        // A dropped client socket shouldn't take the whole daemon down.
        signal(SIGPIPE, SIG_IGN);

        uint16_t port = IOSPY_DEFAULT_PORT;

        // ioscpyd [--port N] [--wifi on|off] [--wifi-status]
        for (int i = 1; i < argc; i++) {
            if (strcmp(argv[i], "--port") == 0 && i + 1 < argc) {
                port = (uint16_t)atoi(argv[++i]);
            } else if (strcmp(argv[i], "--wifi") == 0 && i + 1 < argc) {
                const char *value = argv[++i];
                BOOL on = (strcmp(value, "on") == 0 || strcmp(value, "1") == 0);
                if (!IOSPYWifiSetEnabled(on)) {
                    fprintf(stderr, "[ioscpyd] couldn't save the Wi-Fi setting\n");
                    return 1;
                }
                printf("wifi %s\n", on ? "enabled" : "disabled");
                return 0;
            } else if (strcmp(argv[i], "--wifi-status") == 0) {
                printWifiStatus();
                return 0;
            } else if (strcmp(argv[i], "--wifi-rotate-code") == 0) {
                NSString *code = IOSPYWifiRotatePairingCode();
                if (!code) {
                    fprintf(stderr, "[ioscpyd] couldn't write the pairing code\n");
                    return 1;
                }
                printf("%s\n", code.UTF8String);
                return 0;
            }
        }

        IOSPYControlServer *server = [[IOSPYControlServer alloc] initWithPort:port];
        NSError *error = nil;
        if (![server startAndReturnError:&error]) {
            NSLog(@"[ioscpyd] failed to start: %@", error.localizedDescription);
            fprintf(stderr, "[ioscpyd] failed to start: %s\n",
                    error.localizedDescription.UTF8String);
            return 1;
        }

        // Frame channel for the tweak to feed captured frames into.
        [[IOSPYFrameIngest shared] startOnPort:IOSPY_FRAME_PORT];

        [server runLoop];
    }
    return 0;
}
