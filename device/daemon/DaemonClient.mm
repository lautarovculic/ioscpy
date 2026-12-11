#import "DaemonClient.h"
#import "Protocol.h"
#import "WifiConfig.h"
#import "Detect.h"

#import <sys/socket.h>
#import <netinet/in.h>
#import <netinet/tcp.h>
#import <arpa/inet.h>
#import <unistd.h>
#import <errno.h>

@implementation IOSPYDaemonStatus
@end

// What a ctl-role client announces in HELLO. Not the daemon's version; that comes
// back in HELLO_ACK.
static NSString *const kClientVersion = @"0.2.0";

// Long enough for a listener to bind, short enough that a wedged daemon doesn't
// hang the Settings app or a script.
static const int kReplyTimeout = 8;

// Versions from the last successful handshake, so the capability map (older
// daemons don't include them) isn't the only source.
static NSString *lastDaemonVersion = nil;
static NSInteger lastProtocolVersion = 0;

NSString *IOSPYDaemonErrorText(NSData *payload, NSString *fallback) {
    if (payload.length) {
        id object = [NSJSONSerialization JSONObjectWithData:payload options:0 error:nil];
        if ([object isKindOfClass:[NSDictionary class]]) {
            NSString *message = ((NSDictionary *)object)[@"message"];
            if ([message isKindOfClass:[NSString class]] && message.length) {
                return message;
            }
        }
    }
    return fallback;
}

int IOSPYDaemonConnect(NSString **error) {
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) {
        if (error) *error = @"couldn't open a socket";
        return -1;
    }
    struct sockaddr_in addr;
    memset(&addr, 0, sizeof(addr));
    addr.sin_family = AF_INET;
    addr.sin_port = htons(IOSPY_DEFAULT_PORT);
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    if (connect(fd, (struct sockaddr *)&addr, sizeof(addr)) != 0) {
        if (error) {
            *error = [NSString stringWithFormat:
                          @"the ioscpy daemon isn't running (nothing on 127.0.0.1:%u)",
                          IOSPY_DEFAULT_PORT];
        }
        close(fd);
        return -1;
    }
    int yes = 1;
    setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &yes, sizeof(yes));
    struct timeval tv = {kReplyTimeout, 0};
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));
    setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof(tv));

    NSDictionary *hello = @{
        @"role": @"ctl",
        @"host_version": kClientVersion,
        @"protocol_version": @(IOSPY_PROTOCOL_VERSION),
        @"nonce": @"00",
    };
    NSData *body = [NSJSONSerialization dataWithJSONObject:hello options:0 error:nil];
    IOSPYFrameHeader hdr;
    NSData *payload = nil;
    if (!IOSPYWriteFrame(fd, IOSPYMsgHello, IOSPY_CHANNEL_CONTROL, 0, body)) {
        if (error) *error = @"couldn't send the handshake";
        close(fd);
        return -1;
    }
    if (!IOSPYReadFrame(fd, &hdr, &payload) || hdr.type != IOSPYMsgHelloAck) {
        if (error) {
            *error = (hdr.type == IOSPYMsgError)
                         ? IOSPYDaemonErrorText(payload, @"the daemon refused the connection")
                         : @"the daemon didn't answer";
        }
        close(fd);
        return -1;
    }
    id object = [NSJSONSerialization JSONObjectWithData:payload options:0 error:nil];
    if (![object isKindOfClass:[NSDictionary class]]) {
        if (error) *error = @"the daemon sent an unreadable handshake";
        close(fd);
        return -1;
    }
    NSString *token = ((NSDictionary *)object)[@"session_token"];
    if (![token isKindOfClass:[NSString class]] ||
        !IOSPYWriteFrame(fd, IOSPYMsgAuthenticate, IOSPY_CHANNEL_CONTROL, 0,
                         [token dataUsingEncoding:NSUTF8StringEncoding])) {
        if (error) *error = @"the daemon didn't accept this session";
        close(fd);
        return -1;
    }
    // Stash the versions from HELLO_ACK: it carries them on every protocol version,
    // while the capability map only gained them in protocol 5.
    lastDaemonVersion = ((NSDictionary *)object)[@"daemon_version"];
    lastProtocolVersion = [((NSDictionary *)object)[@"protocol_version"] integerValue];
    return fd;
}

static BOOL readWifiInfo(int fd, NSString **pairingCode, BOOL *listening,
                         BOOL *saved, NSString **error);

IOSPYDaemonStatus *IOSPYDaemonReadStatus(int fd, NSString **error) {
    if (!IOSPYWriteFrame(fd, IOSPYMsgCapabilitiesRequest, IOSPY_CHANNEL_CONTROL, 0, nil)) {
        if (error) *error = @"couldn't ask the daemon for its state";
        return nil;
    }
    for (int i = 0; i < 16; i++) {
        IOSPYFrameHeader hdr;
        NSData *payload = nil;
        if (!IOSPYReadFrame(fd, &hdr, &payload)) {
            if (error) *error = @"the daemon closed the connection";
            return nil;
        }
        if (hdr.type == IOSPYMsgError) {
            if (error) *error = IOSPYDaemonErrorText(payload, @"the daemon reported an error");
            return nil;
        }
        if (hdr.type != IOSPYMsgCapabilitiesResponse) {
            continue; // the greeting LOG line, or anything else we don't need
        }
        id object = [NSJSONSerialization JSONObjectWithData:payload options:0 error:nil];
        if (![object isKindOfClass:[NSDictionary class]]) {
            if (error) *error = @"the daemon sent an unreadable capability map";
            return nil;
        }
        NSDictionary *caps = object;
        IOSPYDaemonStatus *status = [IOSPYDaemonStatus new];
        status.reachable = YES;
        status.daemonVersion = caps[@"daemon_version"] ?: lastDaemonVersion ?: @"?";
        status.protocolVersion = caps[@"protocol_version"]
                                     ? [caps[@"protocol_version"] integerValue]
                                     : lastProtocolVersion;
        // wifi_enabled in the capability map is the live listener; the file is
        // the persisted intent. Show the file (that's what survives a respring)
        // and keep the live value so the pane can warn when they disagree.
        status.wifiListening = [caps[@"wifi_enabled"] boolValue];
        status.wifiEnabled = status.wifiListening;
        status.pairingCode = @"";
        // Ask for the persisted switch and the code. The file is 0600 root, so
        // reading it here only works when this client happens to be root; the
        // daemon is the process that may always read it.
        BOOL listening = status.wifiListening;
        BOOL saved = status.wifiListening;
        NSString *code = nil;
        if (readWifiInfo(fd, &code, &listening, &saved, NULL)) {
            status.wifiListening = listening;
            status.wifiEnabled = saved;
            status.pairingCode = code ?: @"";
        }
        status.tweakConnected = [caps[@"input_backends"] count] > 0;
        status.jailbreakLayout = caps[@"jailbreak_layout"] ?: @"";
        status.injectionFramework = caps[@"injection_framework"] ?: @"";
        return status;
    }
    if (error) *error = @"the daemon didn't send a capability map";
    return nil;
}

// Send WIFI_INFO_REQUEST and read the WIFI_INFO reply.
static BOOL readWifiInfo(int fd, NSString **pairingCode, BOOL *listening,
                         BOOL *saved, NSString **error) {
    if (!IOSPYWriteFrame(fd, IOSPYMsgWifiInfoRequest, IOSPY_CHANNEL_CONTROL, 0, nil)) {
        if (error) *error = @"couldn't ask the daemon for the Wi-Fi state";
        return NO;
    }
    for (int i = 0; i < 16; i++) {
        IOSPYFrameHeader hdr;
        NSData *payload = nil;
        if (!IOSPYReadFrame(fd, &hdr, &payload)) {
            if (error) *error = @"the daemon closed the connection";
            return NO;
        }
        if (hdr.type == IOSPYMsgError) {
            if (error) *error = IOSPYDaemonErrorText(payload, @"the daemon refused the request");
            return NO;
        }
        if (hdr.type != IOSPYMsgWifiInfo) {
            continue;
        }
        id object = [NSJSONSerialization JSONObjectWithData:payload options:0 error:nil];
        if (![object isKindOfClass:[NSDictionary class]]) {
            if (error) *error = @"the daemon sent unreadable Wi-Fi state";
            return NO;
        }
        NSDictionary *info = object;
        if (pairingCode) *pairingCode = info[@"pairing_code"] ?: @"";
        if (listening) *listening = [info[@"wifi_listening"] boolValue];
        if (saved) *saved = [info[@"wifi_enabled"] boolValue];
        return YES;
    }
    if (error) *error = @"the daemon didn't send its Wi-Fi state";
    return NO;
}

BOOL IOSPYDaemonFetchWifiInfo(BOOL *enabled, BOOL *listening, NSString **pairingCode,
                              NSString **error) {
    int fd = IOSPYDaemonConnect(error);
    if (fd < 0) {
        return NO;
    }
    BOOL ok = readWifiInfo(fd, pairingCode, listening, enabled, error);
    close(fd);
    return ok;
}

BOOL IOSPYDaemonSetWifiEnabled(int fd, BOOL enabled, NSString **error) {
    uint8_t flag = enabled ? 1 : 0;
    if (!IOSPYWriteFrame(fd, IOSPYMsgWifiMode, IOSPY_CHANNEL_CONTROL, 0,
                         [NSData dataWithBytes:&flag length:1])) {
        if (error) *error = @"couldn't send the request";
        return NO;
    }
    for (int i = 0; i < 16; i++) {
        IOSPYFrameHeader hdr;
        NSData *payload = nil;
        if (!IOSPYReadFrame(fd, &hdr, &payload)) {
            // The reply can be lost after the listener already flipped, so ask the
            // daemon for the effective state instead of guessing from the file
            // (which this process may not even be allowed to read).
            BOOL listening = NO;
            if (readWifiInfo(fd, NULL, &listening, NULL, NULL) && listening == enabled) {
                return YES;
            }
            if (error) *error = @"the daemon closed the connection without confirming";
            return NO;
        }
        if (hdr.type == IOSPYMsgLog) {
            return YES;
        }
        if (hdr.type == IOSPYMsgError) {
            if (error) *error = IOSPYDaemonErrorText(payload, @"the daemon refused the change");
            return NO;
        }
    }
    if (error) *error = @"the daemon didn't confirm the change";
    return NO;
}

NSString *IOSPYDaemonRotatePairingCode(NSString **error) {
    // Must go through the daemon: the file is 0600 root and this often runs as
    // `mobile` (the Settings pane), which cannot write it.
    int fd = IOSPYDaemonConnect(error);
    if (fd < 0) {
        return nil;
    }
    NSString *code = nil;
    if (!IOSPYWriteFrame(fd, IOSPYMsgWifiRotateCode, IOSPY_CHANNEL_CONTROL, 0, nil)) {
        if (error) *error = @"couldn't send the request";
        close(fd);
        return nil;
    }
    for (int i = 0; i < 16; i++) {
        IOSPYFrameHeader hdr;
        NSData *payload = nil;
        if (!IOSPYReadFrame(fd, &hdr, &payload)) {
            if (error) *error = @"the daemon closed the connection";
            break;
        }
        if (hdr.type == IOSPYMsgError) {
            if (error) *error = IOSPYDaemonErrorText(payload, @"the daemon refused the change");
            break;
        }
        if (hdr.type != IOSPYMsgWifiInfo) {
            continue;
        }
        id object = [NSJSONSerialization JSONObjectWithData:payload options:0 error:nil];
        code = [object isKindOfClass:[NSDictionary class]] ? object[@"pairing_code"] : nil;
        break;
    }
    close(fd);
    if (!code.length) {
        if (error && !*error) *error = @"the daemon didn't return a new code";
        return nil;
    }
    return code;
}


NSString *IOSPYDaemonSetPairingCode(NSString *code, NSString **error) {
    int fd = IOSPYDaemonConnect(error);
    if (fd < 0) {
        return nil;
    }
    NSData *body = [NSJSONSerialization dataWithJSONObject:@{@"pairing_code": code ?: @""}
                                                   options:0
                                                     error:nil];
    if (!body || !IOSPYWriteFrame(fd, IOSPYMsgWifiSetCode, IOSPY_CHANNEL_CONTROL, 0, body)) {
        if (error) *error = @"couldn't send the request";
        close(fd);
        return nil;
    }
    NSString *stored = nil;
    for (int i = 0; i < 16; i++) {
        IOSPYFrameHeader hdr;
        NSData *payload = nil;
        if (!IOSPYReadFrame(fd, &hdr, &payload)) {
            if (error) *error = @"the daemon closed the connection";
            break;
        }
        if (hdr.type == IOSPYMsgError) {
            if (error) *error = IOSPYDaemonErrorText(payload, @"the daemon refused the code");
            break;
        }
        if (hdr.type != IOSPYMsgWifiInfo) {
            continue;
        }
        id object = [NSJSONSerialization JSONObjectWithData:payload options:0 error:nil];
        stored = [object isKindOfClass:[NSDictionary class]] ? object[@"pairing_code"] : nil;
        break;
    }
    close(fd);
    if (!stored.length) {
        if (error && !*error) *error = @"the daemon didn't return the code";
        return nil;
    }
    return stored;
}

IOSPYDaemonStatus *IOSPYDaemonFetchStatus(NSString **error) {
    NSString *why = nil;
    int fd = IOSPYDaemonConnect(&why);
    if (fd < 0) {
        if (error) *error = why;
        return nil;
    }
    IOSPYDaemonStatus *status = IOSPYDaemonReadStatus(fd, &why);
    close(fd);
    if (!status && error) *error = why;
    return status;
}

BOOL IOSPYDaemonApplyWifiEnabled(BOOL enabled, NSString **error) {
    NSString *why = nil;
    int fd = IOSPYDaemonConnect(&why);
    if (fd < 0) {
        if (error) *error = why;
        return NO;
    }
    BOOL ok = IOSPYDaemonSetWifiEnabled(fd, enabled, &why);
    close(fd);
    if (!ok && error) *error = why;
    return ok;
}
