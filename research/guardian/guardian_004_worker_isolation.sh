#!/bin/bash
# Synthetic CPU process-isolation probe; not a GPU/owner-confidentiality proof.
# No downloads, real models, keys, system-policy changes, or persistent installs.
# Default: same-user reader. --admin-test: root readers ONLY, normal-user workers.
set -u
umask 077
admin=0
case "${1:-}" in "") ;; --admin-test) admin=1 ;; *) echo "Usage: bash $0 [--admin-test]"; exit 2 ;; esac
[[ $# -le 1 ]] || { echo "ERROR=UNEXPECTED_ARGUMENTS"; exit 2; }
[[ "$(uname -s)" == Darwin ]] || { echo "MACOS_EXECUTION=NOT_PERFORMED_HERE"; echo "ERROR=MACOS_REQUIRED"; exit 2; }
[[ $EUID -ne 0 ]] || { echo "ERROR=RUN_SCRIPT_AS_NORMAL_USER_USE_ADMIN_TEST_FLAG"; exit 2; }
dir="$(mktemp -d "${TMPDIR:-/tmp}/swarm-guardian-004.XXXXXX")" || exit 1
control_pid=""; protected_pid=""
cleanup() {
    local p killed=""
    # Only this shell's running/stopped synthetic workers; no arbitrary PIDs.
    for p in $(jobs -pr) $(jobs -ps); do
        [[ " $killed " != *" $p "* ]] || continue
        if [[ "$p" == "$control_pid" || "$p" == "$protected_pid" ]]; then
            killed="$killed $p"; kill -KILL "$p" 2>/dev/null || true
        fi
    done
    [[ -z "$control_pid" ]] || wait "$control_pid" 2>/dev/null || true
    [[ -z "$protected_pid" ]] || wait "$protected_pid" 2>/dev/null || true
    control_pid=""; protected_pid=""
    [[ ! -d "$dir" ]] || rm -rf -- "$dir"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP
fail() { echo "SETUP_STATUS=FAILED"; echo "ERROR=$1"; echo "ISOLATION_RESULT=INCONCLUSIVE"; exit 1; }
xcrun --find clang >/dev/null 2>&1 || fail CLANG_NOT_AVAILABLE
echo "GUARDIAN_004_VERSION=1"
echo "SYNTHETIC_DATA_ONLY=true"
echo "SCRIPT_EUID=$EUID"
echo "SIGNING=ADHOC_HARDENED_RUNTIME"
echo "SYSTEM_SECURITY_SETTINGS_CHANGED=false"
echo "=== READ_ONLY_SIP_STATUS ==="
/usr/bin/csrutil status 2>&1 || true

cat > "$dir/fixture.h" <<'C'
#include <errno.h>
#include <inttypes.h>
#include <limits.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
static const char marker[] = "SWARM_GUARDIAN_004_SYNTHETIC_KNOWN_MARKER_ONLY";
C
cat > "$dir/worker.c" <<'C'
#include "fixture.h"
#include <sys/mman.h>
int main(void) {
    void *p = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    if (p == MAP_FAILED) { perror("mmap"); return 1; }
    memcpy(p, marker, sizeof(marker));
    printf("%ld 0x%" PRIxPTR " %zu %lu\n", (long)getpid(), (uintptr_t)p,
           sizeof(marker), (unsigned long)geteuid());
    fflush(stdout);
    alarm(600); /* Failsafe lifetime even if the invoking terminal disappears. */
    for (;;) pause();
}
C
cat > "$dir/reader.c" <<'C'
#include "fixture.h"
#include <mach/mach.h>
#include <mach/mach_error.h>
#include <mach/mach_vm.h>
static void timeout_handler(int unused) {
    (void)unused;
    static const char message[] = "READER_RESULT=TIMEOUT\n";
    (void)write(STDOUT_FILENO, message, sizeof(message) - 1);
    _exit(124);
}
static int parse_u64(const char *s, uint64_t *v) {
    char *end = NULL;
    if (!s || !*s || *s == '-' || *s == '+') return 0;
    errno = 0;
    unsigned long long parsed = strtoull(s, &end, 0);
    if (errno || !end || *end) return 0;
    *v = (uint64_t)parsed;
    return 1;
}
int main(int argc, char **argv) {
    uint64_t pid_value = 0, address = 0, size = 0;
    setvbuf(stdout, NULL, _IONBF, 0);
    printf("READER_UID=%lu\nREADER_EUID=%lu\n", (unsigned long)getuid(), (unsigned long)geteuid());
    if (argc != 4 || !parse_u64(argv[1], &pid_value) || pid_value == 0 || pid_value > INT_MAX ||
        !parse_u64(argv[2], &address) || !address || !parse_u64(argv[3], &size) || size != sizeof(marker)) {
        puts("READER_RESULT=INVALID_ARGUMENTS"); return 2;
    }
    struct sigaction action;
    memset(&action, 0, sizeof(action));
    action.sa_handler = timeout_handler;
    sigemptyset(&action.sa_mask);
    if (sigaction(SIGALRM, &action, NULL) != 0) { puts("READER_RESULT=WATCHDOG_ERROR"); return 2; }
    alarm(15); /* Includes authorization waits inside task_for_pid; no GNU timeout. */
    printf("TARGET_PID=%llu\nSYNTHETIC_BYTES=%llu\n", (unsigned long long)pid_value, (unsigned long long)size);
    if (kill((pid_t)pid_value, 0) != 0) { puts("READER_RESULT=TARGET_UNAVAILABLE"); return 2; }
    mach_port_t task = MACH_PORT_NULL;
    kern_return_t kr = task_for_pid(mach_task_self(), (pid_t)pid_value, &task);
    printf("TASK_FOR_PID_KERN_RETURN=%d\nTASK_FOR_PID_MESSAGE=%s\n", kr, mach_error_string(kr));
    if (kr != KERN_SUCCESS) {
        puts(kill((pid_t)pid_value, 0) == 0 ? "READER_RESULT=TASK_PORT_DENIED" : "READER_RESULT=TARGET_UNAVAILABLE");
        return 0;
    }
    char out[sizeof(marker)];
    memset(out, 0, sizeof(out));
    mach_vm_size_t actual = 0;
    kr = mach_vm_read_overwrite(task, (mach_vm_address_t)address, sizeof(out),
                                (mach_vm_address_t)(uintptr_t)out, &actual);
    printf("VM_READ_KERN_RETURN=%d\nVM_READ_BYTES=%llu\n", kr, (unsigned long long)actual);
    (void)mach_port_deallocate(mach_task_self(), task);
    if (kr != KERN_SUCCESS) { puts("READER_RESULT=READ_FAILED"); return 0; }
    if (actual != sizeof(marker) || memcmp(out, marker, sizeof(marker))) {
        puts("READER_RESULT=MARKER_MISMATCH"); return 0;
    }
    puts("READER_RESULT=SYNTHETIC_READBACK_SUCCEEDED");
    return 0;
}
C
cat > "$dir/control.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>com.apple.security.get-task-allow</key><true/></dict></plist>
PLIST
cat > "$dir/reader.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>com.apple.security.cs.debugger</key><true/></dict></plist>
PLIST
xcrun clang -O2 -Wall -Wextra -Werror "$dir/worker.c" -o "$dir/worker_control" || fail WORKER_BUILD_FAILED
cp "$dir/worker_control" "$dir/worker_protected" || fail WORKER_COPY_FAILED
xcrun clang -O2 -Wall -Wextra -Werror "$dir/reader.c" -o "$dir/reader" || fail READER_BUILD_FAILED
/usr/bin/codesign --force --sign - --options runtime --entitlements "$dir/control.plist" "$dir/worker_control" || fail CONTROL_SIGNING_FAILED
# The protected worker deliberately has no get-task-allow entitlement.
/usr/bin/codesign --force --sign - --options runtime "$dir/worker_protected" || fail PROTECTED_SIGNING_FAILED
/usr/bin/codesign --force --sign - --options runtime --entitlements "$dir/reader.plist" "$dir/reader" || fail READER_SIGNING_FAILED
for binary in worker_control worker_protected reader; do
    /usr/bin/codesign --verify --strict "$dir/$binary" || fail SIGNATURE_VERIFICATION_FAILED
    /usr/bin/codesign --display --verbose=2 "$dir/$binary" > "$dir/$binary.signature" 2>&1 || fail SIGNATURE_DISPLAY_FAILED
    grep -q 'flags=.*runtime' "$dir/$binary.signature" || fail HARDENED_RUNTIME_FLAG_MISSING
    /usr/bin/codesign --display --entitlements - --xml "$dir/$binary" > "$dir/$binary.entitlements" 2> "$dir/$binary.entitlement_diagnostics" || fail ENTITLEMENT_INSPECTION_FAILED
    if [[ -s "$dir/$binary.entitlements" ]]; then /usr/bin/plutil -lint "$dir/$binary.entitlements" >/dev/null || fail MALFORMED_SIGNED_ENTITLEMENTS; fi
    echo "=== SIGNATURE $binary ==="
    cat "$dir/$binary.signature"
done
control_ent="$(/usr/libexec/PlistBuddy -c 'Print :com.apple.security.get-task-allow' "$dir/worker_control.entitlements")" || fail CONTROL_ENTITLEMENT_MISSING
[[ "$control_ent" == true ]] || fail CONTROL_ENTITLEMENT_NOT_TRUE
reader_ent="$(/usr/libexec/PlistBuddy -c 'Print :com.apple.security.cs.debugger' "$dir/reader.entitlements")" || fail READER_ENTITLEMENT_MISSING
[[ "$reader_ent" == true ]] || fail READER_ENTITLEMENT_NOT_TRUE
if [[ -s "$dir/worker_protected.entitlements" ]] && /usr/libexec/PlistBuddy -c 'Print :com.apple.security.get-task-allow' "$dir/worker_protected.entitlements" >/dev/null 2>&1; then fail PROTECTED_WORKER_HAS_DEBUG_ENTITLEMENT; fi
"$dir/worker_control" > "$dir/control.info" 2> "$dir/control.err" & control_pid=$!
"$dir/worker_protected" > "$dir/protected.info" 2> "$dir/protected.err" & protected_pid=$!
ready() {
    local name="$1" expected_pid="$2" i
    for i in {1..100}; do
        if read -r r_pid r_addr r_bytes r_uid < "$dir/$name.info"; then
            [[ "$r_pid" == "$expected_pid" && "$r_uid" == "$EUID" && "$r_addr" =~ ^0x[[:xdigit:]]+$ && "$r_bytes" =~ ^[0-9]+$ ]] || fail INVALID_WORKER_ADVERTISEMENT
            return 0
        fi
        sleep 0.1
    done
    cat "$dir/$name.err"
    fail WORKER_STARTUP_FAILED
}
ready control "$control_pid"; control_addr="$r_addr"; control_bytes="$r_bytes"
ready protected "$protected_pid"; protected_addr="$r_addr"; protected_bytes="$r_bytes"
echo "WORKER_EUID=$r_uid"
echo "SETUP_STATUS=READY"
echo "SIGNED_ENTITLEMENTS_VERIFIED=true"
echo "CONTROL_GET_TASK_ALLOW=$control_ent"
echo "PROTECTED_GET_TASK_ALLOW=ABSENT"
echo "READER_DEBUGGER_ENTITLEMENT=$reader_ent"
echo "READER_TIMEOUT_SECONDS=15"
if [[ $admin == 1 ]]; then
    echo "TEST_MODE=ADMIN_READER_ONLY"
    echo "SAME_USER_READER_TEST=SKIPPED_ADMIN_MODE"
    echo "SUDO_SCOPE=ONLY_THIS_TEMPORARY_SYNTHETIC_READER"
    echo "Sudo may request your password; both workers remain ordinary-user processes."
else
    echo "TEST_MODE=SAME_USER_READER"
    echo "ROOT_READER_TEST=NOT_TESTED"
    echo "macOS may request debugger authorization. Denial or inaccessible SSH dialogs can make this inconclusive."
fi
run_reader() {
    local name="$1" pid="$2" address="$3" bytes="$4" code=0 alive=0 child reader_uid expected_uid="$EUID"
    echo "=== TARGET=$name ==="
    if [[ $admin == 1 ]]; then
        expected_uid=0
        /usr/bin/sudo -u root -- "$dir/reader" "$pid" "$address" "$bytes" > "$dir/$name.read" 2>&1 || code=$?
    else
        "$dir/reader" "$pid" "$address" "$bytes" > "$dir/$name.read" 2>&1 || code=$?
    fi
    cat "$dir/$name.read"
    echo "READER_PROCESS_EXIT=$code"
    outcome="$(awk -F= '/^READER_RESULT=/{r=$2} END{print r}' "$dir/$name.read")"
    [[ -n "$outcome" ]] || outcome=READER_UNAVAILABLE
    reader_uid="$(awk -F= '/^READER_EUID=/{r=$2} END{print r}' "$dir/$name.read")"
    if [[ -n "$reader_uid" && "$reader_uid" != "$expected_uid" ]]; then outcome=READER_IDENTITY_MISMATCH; fi
    for child in $(jobs -pr); do [[ "$child" != "$pid" ]] || alive=1; done
    echo "TARGET_STILL_RUNNING=$alive"
    if [[ $alive != 1 && "$outcome" == TASK_PORT_DENIED ]]; then outcome=TARGET_UNAVAILABLE; fi
}
run_reader control "$control_pid" "$control_addr" "$control_bytes"; control_outcome="$outcome"
run_reader protected "$protected_pid" "$protected_addr" "$protected_bytes"; protected_outcome="$outcome"
echo "CONTROL_OUTCOME=$control_outcome"
echo "PROTECTED_OUTCOME=$protected_outcome"
if [[ "$protected_outcome" == SYNTHETIC_READBACK_SUCCEEDED ]]; then
    echo "ISOLATION_RESULT=NOT_ISOLATED_FOR_TESTED_API"
elif [[ "$control_outcome" == SYNTHETIC_READBACK_SUCCEEDED && "$protected_outcome" == TASK_PORT_DENIED ]]; then
    echo "ISOLATION_RESULT=OBSERVED_FOR_TESTED_API"
else
    echo "ISOLATION_RESULT=INCONCLUSIVE"
    echo "CALIBRATION_NOTE=Both_blocked_or_reader_error_does_not_establish_target_isolation"
fi
echo "MACOS_EXECUTION=PERFORMED"
echo "TESTED_API=task_for_pid_then_mach_vm_read_overwrite"
echo "GPU_CONTEXT_ISOLATION=NOT_TESTED"
echo "GPU_CODE_ATTESTATION=NOT_IMPLEMENTED"
echo "SECURE_MODEL_LOADING=NOT_IMPLEMENTED"
echo "OWNER_LEVEL_CONFIDENTIALITY=UNVERIFIED"
echo "PRODUCTION_KEY_RELEASE=DENIED"
