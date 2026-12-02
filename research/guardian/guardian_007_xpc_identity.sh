#!/bin/bash
# Guardian-007: local XPC recipient identity diagnostic.
# Synthetic data only. No sudo, model, networking, OS policy or production changes.
# Creates temporary, uniquely named user launchd jobs; removes them on exit.
set -u
umask 077
[[ "$(uname -s)" == Darwin && $EUID -ne 0 && $# == 0 ]] || { echo "ERROR=MACOS_NORMAL_USER_REQUIRED"; exit 2; }
parent="$HOME/swarm-guardian-research"
mkdir -p "$parent" || exit 1
dir="$(mktemp -d "$parent/guardian_007.XXXXXX")" || exit 1
dir="$(cd "$dir" && pwd -P)" || exit 1
domain="gui/$EUID"
if ! /bin/launchctl print "$domain" >/dev/null 2>&1; then domain="user/$EUID"; fi
/bin/launchctl print "$domain" >/dev/null 2>&1 || { echo "ERROR=USER_BOOTSTRAP_DOMAIN_UNAVAILABLE"; exit 1; }
nonce="$(/usr/bin/uuidgen | tr '[:upper:]' '[:lower:]')" || exit 1
active=""
cleanup_job() {
    [[ -n "$active" ]] || return 0
    /bin/launchctl bootout "$domain/$active" >/dev/null 2>&1 || true
    if /bin/launchctl print "$domain/$active" >/dev/null 2>&1; then
        echo "CLEANUP_REQUIRED=launchctl bootout $domain/$active"
        return 1
    fi
    echo "TEMPORARY_JOB_REMOVED=$active"
    active=""
}
trap cleanup_job EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP
fail() { echo "RESEARCH_RESULT=INCONCLUSIVE"; echo "ERROR=$1"; echo "LOG_DIR=$dir"; echo "PRODUCTION_KEY_RELEASE=DENIED"; exit 1; }
echo "GUARDIAN_007_VERSION=3"
echo "SYNTHETIC_DATA_ONLY=true"
echo "SYSTEM_SECURITY_SETTINGS_CHANGED=false"
echo "USER_BOOTSTRAP_DOMAIN=$domain"
echo "LOG_DIR=$dir"
sw_vers
/usr/bin/csrutil status
xcrun --find clang >/dev/null || fail CLANG_NOT_AVAILABLE

cat > "$dir/probe.c" <<'C'
#include <Security/Security.h>
#include <Security/SecCode.h>
#include <CoreFoundation/CoreFoundation.h>
#include <CommonCrypto/CommonDigest.h>
#include <xpc/xpc.h>
#include <dispatch/dispatch.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <time.h>

// Clear this explicit CPU allocation without depending on a platform-specific API.
// This does not establish physical zeroization or erase copies held by XPC.
static void logical_clear(void *p, size_t n) {
    volatile unsigned char *v = p;
    while (n--) *v++ = 0;
}
static void digest(const void *p, size_t n, char out[65]) {
    unsigned char hash[CC_SHA256_DIGEST_LENGTH];
    CC_SHA256(p, (CC_LONG)n, hash);
    for (size_t i = 0; i < sizeof(hash); ++i) snprintf(out + 2*i, 3, "%02x", hash[i]);
}
static double monotonic(void) {
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC, &t)) return 0;
    return (double)t.tv_sec + (double)t.tv_nsec / 1e9;
}
static void watchdog(int sig) {
    (void)sig;
    static const char s[] = "WATCHDOG_TIMEOUT=true\n";
    (void)write(STDOUT_FILENO, s, sizeof(s)-1);
    _exit(124);
}
static int server(const char *service, const char *hash, int gated) {
    char requirement[128];
    snprintf(requirement, sizeof(requirement), "cdhash H\"%s\"", hash);
    CFStringRef requirementText = CFStringCreateWithCString(NULL, requirement, kCFStringEncodingUTF8);
    SecRequirementRef pin = NULL;
    if (!requirementText) return 2;
    OSStatus compiled = SecRequirementCreateWithString(requirementText, kSecCSDefaultFlags, &pin);
    CFRelease(requirementText);
    if (compiled != errSecSuccess || !pin) {
        printf("REQUIREMENT_COMPILE_OSSTATUS=%d\n", (int)compiled);
        return 2;
    }
    xpc_connection_t listener = xpc_connection_create_mach_service(service, dispatch_get_main_queue(), XPC_CONNECTION_MACH_SERVICE_LISTENER);
    if (!listener) return 2;
    xpc_connection_set_event_handler(listener, ^(xpc_object_t event) {
        if (xpc_get_type(event) != XPC_TYPE_CONNECTION) return;
        xpc_connection_t peer = (xpc_connection_t)event;
        xpc_connection_set_target_queue(peer, dispatch_get_main_queue());
        // Single request per connection. No claim of multi-sender/race resistance.
        __block int used = 0;
        xpc_connection_set_event_handler(peer, ^(xpc_object_t message) {
            if (xpc_get_type(message) != XPC_TYPE_DICTIONARY || used) return;
            used = 1;
            const char *claim = xpc_dictionary_get_string(message, "claimed_cdhash");
            const char *caseID = xpc_dictionary_get_string(message, "case");
            if (!claim || !caseID || strlen(caseID) > 40 || strcmp(claim, hash)) return;
            xpc_object_t reply = xpc_dictionary_create_reply(message);
            if (!reply) return;
            // Do not identify the requester by a PID, path, or client-supplied hash.
            // Ask Security.framework for the sender associated with the XPC message.
            double begin = monotonic();
            SecCodeRef code = NULL;
            OSStatus identity = SecCodeCreateWithXPCMessage(message, kSecCSDefaultFlags, &code);
            OSStatus validity = -1, match = -1;
            if (identity == errSecSuccess && code) {
                validity = SecCodeCheckValidity(code, kSecCSDefaultFlags, NULL);
                if (validity == errSecSuccess)
                    match = SecCodeCheckValidity(code, kSecCSDefaultFlags, pin);
                CFRelease(code);
            }
            double elapsed = (monotonic() - begin) * 1000;
            const char *decision = "ERROR_IDENTITY";
            if (identity == errSecSuccess && validity == errSecSuccess) {
                if (match == errSecSuccess || match == errSecCSReqFailed)
                    decision = (!gated || match == errSecSuccess) ? "ISSUED" : "DENIED_REQUIREMENT";
            }
            printf("CASE=%s IDENTITY_OSSTATUS=%d VALIDITY_OSSTATUS=%d REQUIREMENT_OSSTATUS=%d CHECK_MS=%.3f DECISION=%s\n",
                   caseID, (int)identity, (int)validity, (int)match, elapsed, decision);
            xpc_dictionary_set_string(reply, "decision", decision);
            if (!strcmp(decision, "ISSUED")) {
                unsigned char marker[32];
                char hex[65];
                arc4random_buf(marker, sizeof(marker));
                digest(marker, sizeof(marker), hex);
                xpc_dictionary_set_data(reply, "synthetic_marker", marker, sizeof(marker));
                logical_clear(marker, sizeof(marker));
                printf("ISSUED_CASE=%s MARKER_SHA256=%s\n", caseID, hex);
            }
            xpc_connection_send_message(peer, reply);
            xpc_release(reply);
        });
        xpc_connection_resume(peer);
    });
    xpc_connection_resume(listener);
    printf("BROKER_READY=true MODE=%s\n", gated ? "PINNED" : "OPEN_CONTROL");
    dispatch_main();
}
static int client(const char *service, const char *claim, const char *caseID) {
    xpc_connection_t c = xpc_connection_create_mach_service(service, NULL, 0);
    if (!c) return 2;
    xpc_connection_set_event_handler(c, ^(xpc_object_t event) { (void)event; });
    xpc_connection_resume(c);
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_string(request, "claimed_cdhash", claim);
    xpc_dictionary_set_string(request, "case", caseID);
    double begin = monotonic();
    xpc_object_t reply = xpc_connection_send_message_with_reply_sync(c, request);
    printf("LOCAL_XPC_ROUNDTRIP_MS=%.3f\n", (monotonic() - begin) * 1000);
    xpc_release(request);
    if (!reply || xpc_get_type(reply) != XPC_TYPE_DICTIONARY) {
        puts("CLIENT_RESULT=TRANSPORT_ERROR");
        return 2;
    }
    const char *decision = xpc_dictionary_get_string(reply, "decision");
    size_t n = 0;
    const void *marker = xpc_dictionary_get_data(reply, "synthetic_marker", &n);
    printf("CLIENT_CASE=%s\nCLIENT_SYNTHETIC_BYTES=%zu\n", caseID, n);
    int rc = 2;
    if (decision && !strcmp(decision, "ISSUED") && marker && n == 32) {
        char hex[65]; digest(marker, n, hex);
        printf("CLIENT_MARKER_SHA256=%s\nCLIENT_RESULT=ISSUED\n", hex);
        rc = 0;
    } else if (decision && !strcmp(decision, "DENIED_REQUIREMENT") && !marker && n == 0) {
        puts("CLIENT_RESULT=DENIED_REQUIREMENT");
        rc = 0;
    } else {
        puts("CLIENT_RESULT=INCONCLUSIVE");
    }
    xpc_release(reply);
    xpc_connection_cancel(c);
    xpc_release(c);
    return rc;
}
int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    signal(SIGALRM, watchdog);
    if (argc != 5 || strlen(argv[3]) != 40) return 2;
    if (!strcmp(argv[1], "server")) {
        if (strcmp(argv[4], "open") && strcmp(argv[4], "pinned")) return 2;
        alarm(90);
        return server(argv[2], argv[3], !strcmp(argv[4], "pinned"));
    }
    if (!strcmp(argv[1], "client")) {
        alarm(10);
        return client(argv[2], argv[3], argv[4]);
    }
    return 2;
}
C
cat > "$dir/debug.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>com.apple.security.get-task-allow</key><true/></dict></plist>
PLIST
xcrun clang -O2 -Wall -Wextra -fblocks -framework Security -framework CoreFoundation "$dir/probe.c" -o "$dir/approved" || fail BUILD_FAILED
cp "$dir/approved" "$dir/resigned" || fail COPY_FAILED
cp "$dir/approved" "$dir/broker" || fail COPY_FAILED
/usr/bin/codesign --force --sign - --options runtime --identifier com.swarm.guardian007.worker "$dir/approved" || fail APPROVED_SIGN_FAILED
/usr/bin/codesign --force --sign - --options runtime --identifier com.swarm.guardian007.worker --entitlements "$dir/debug.plist" "$dir/resigned" || fail RESIGNED_SIGN_FAILED
/usr/bin/codesign --force --sign - --options runtime --identifier com.swarm.guardian007.broker "$dir/broker" || fail BROKER_SIGN_FAILED
for binary in approved resigned broker; do
    /usr/bin/codesign --verify --strict "$dir/$binary" || fail SIGNATURE_INVALID
done
cdhash() { /usr/bin/codesign -d --verbose=4 "$1" 2>&1 | awk -F= '/^CDHash=/{print $2}'; }
pin="$(cdhash "$dir/approved")"
other="$(cdhash "$dir/resigned")"
[[ "$pin" =~ ^[0-9a-f]{40}$ && "$other" =~ ^[0-9a-f]{40}$ && "$pin" != "$other" ]] || fail INVALID_OR_IDENTICAL_CDHASH
echo "APPROVED_CDHASH=$pin"
echo "RESIGNED_CDHASH=$other"
req="cdhash H\"$pin\""
# The codesign CLI needs '=' for literal requirement text; the Security API does not.
/usr/bin/codesign --verify --strict -R "=$req" "$dir/approved" || fail APPROVED_STATIC_REQUIREMENT_FAILED
resigned_static_status=0
/usr/bin/codesign --verify --strict -R "=$req" "$dir/resigned" > "$dir/resigned.static.log" 2>&1 || resigned_static_status=$?
echo "RESIGNED_STATIC_REQUIREMENT_EXIT=$resigned_static_status"
[[ "$resigned_static_status" == 3 ]] || {
    cat "$dir/resigned.static.log"
    fail RESIGNED_STATIC_REQUIREMENT_EXPECTED_MISMATCH_NOT_OBSERVED
}
echo "STATIC_PIN_CONTROL=PASS"
echo "CLAIMED_CDHASH_IDENTICAL_FOR_BOTH=true"

start_broker() {
    local mode="$1" i plist
    service="com.swarm.guardian007.$nonce.$mode"
    plist="$dir/$mode.plist"
    log="$dir/$mode.server.log"
    # Plist paths are encoded via plutil, not interpolated as XML.
    /usr/bin/plutil -create xml1 "$plist" || fail PLIST_CREATE_FAILED
    /usr/bin/plutil -insert Label -string "$service" "$plist" || fail PLIST_FAILED
    /usr/bin/plutil -insert ProgramArguments -json '[]' "$plist" || fail PLIST_FAILED
    /usr/bin/plutil -insert ProgramArguments.0 -string "$dir/broker" "$plist" || fail PLIST_FAILED
    /usr/bin/plutil -insert ProgramArguments.1 -string server "$plist" || fail PLIST_FAILED
    /usr/bin/plutil -insert ProgramArguments.2 -string "$service" "$plist" || fail PLIST_FAILED
    /usr/bin/plutil -insert ProgramArguments.3 -string "$pin" "$plist" || fail PLIST_FAILED
    /usr/bin/plutil -insert ProgramArguments.4 -string "$mode" "$plist" || fail PLIST_FAILED
    /usr/bin/plutil -insert MachServices -json '{}' "$plist" || fail PLIST_FAILED
    # Raw dots in service names must be inserted as a single literal key.
    /usr/bin/plutil -replace MachServices -json "{\"$service\":true}" "$plist" || fail PLIST_FAILED
    /usr/bin/plutil -insert RunAtLoad -bool YES "$plist" || fail PLIST_FAILED
    /usr/bin/plutil -insert StandardOutPath -string "$log" "$plist" || fail PLIST_FAILED
    /usr/bin/plutil -insert StandardErrorPath -string "$dir/$mode.server.err" "$plist" || fail PLIST_FAILED
    /usr/bin/plutil -lint "$plist" || fail PLIST_INVALID
    /bin/launchctl bootstrap "$domain" "$plist" || fail USER_BOOTSTRAP_FAILED
    active="$service"
    for i in {1..100}; do
        if [[ -f "$log" ]] && grep -q '^BROKER_READY=true' "$log"; then return 0; fi
        sleep 0.1
    done
    cat "$dir/$mode.server.err" 2>/dev/null || true
    fail BROKER_STARTUP_FAILED
}
run_case() {
    local binary="$1" caseID="$2" expected="$3" f="$dir/$2.client.log" h serverh
    echo "=== CASE=$caseID ==="
    "$dir/$binary" client "$service" "$pin" "$caseID" > "$f" 2>&1
    local status=$?
    cat "$f"
    echo "CLIENT_EXIT=$status"
    [[ $status == 0 ]] || fail CLIENT_TRANSPORT_OR_IDENTITY_ERROR
    grep -qx "CLIENT_RESULT=$expected" "$f" || fail UNEXPECTED_CLIENT_DECISION
    grep -q "^CASE=$caseID IDENTITY_OSSTATUS=0 VALIDITY_OSSTATUS=0 .* DECISION=$expected$" "$log" || fail SERVER_EVIDENCE_MISMATCH
    if [[ "$expected" == ISSUED ]]; then
        grep -qx 'CLIENT_SYNTHETIC_BYTES=32' "$f" || fail WRONG_SYNTHETIC_LENGTH
        h="$(awk -F= '/^CLIENT_MARKER_SHA256=/{print $2}' "$f")"
        serverh="$(awk -v k="ISSUED_CASE=$caseID" '$1==k {sub(/^MARKER_SHA256=/,"",$2);print $2}' "$log")"
        [[ "$h" =~ ^[0-9a-f]{64}$ && "$h" == "$serverh" ]] || fail MARKER_DIGEST_MISMATCH
    else
        grep -qx 'CLIENT_SYNTHETIC_BYTES=0' "$f" || fail UNEXPECTED_SECRET_BYTES
        if grep -q "^ISSUED_CASE=$caseID " "$log"; then fail DENIED_CASE_ISSUED_MARKER; fi
    fi
    echo "CASE_EVIDENCE=PASS"
}

start_broker open
run_case approved open_approved ISSUED
run_case resigned open_resigned ISSUED
cat "$log"
cleanup_job || fail CLEANUP_FAILED
start_broker pinned
run_case approved pinned_approved ISSUED
run_case resigned pinned_resigned DENIED_REQUIREMENT
run_case approved pinned_approved_after_denial ISSUED
cat "$log"
cleanup_job || fail CLEANUP_FAILED
echo "LOCAL_XPC_RECIPIENT_IDENTITY=OBSERVED_FOR_TESTED_CASES"
echo "REMOTE_ISSUER_ATTESTATION=NOT_IMPLEMENTED"
echo "GPU_CAPTURE_PREVENTION=NOT_TESTED"
echo "GPU_MEMORY_CONFIDENTIALITY=UNVERIFIED"
echo "SESSION_KEY_BINDING=NOT_TESTED"
echo "PRODUCTION_KEY_RELEASE=DENIED"
echo "LOG_DIR=$dir"

