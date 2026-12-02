#!/bin/bash
# Synthetic Metal/process-isolation research. No real models, keys, or policy changes.
# Normal-user workers always. --admin-test elevates ONLY our temporary reader.
set -u
umask 077
admin=0
case "${1:-}" in "") ;; --admin-test) admin=1 ;; --help) echo "Usage: bash $0 [--admin-test]"; exit 0 ;; *) echo "ERROR=UNKNOWN_ARGUMENT"; exit 2 ;; esac
[[ $# -le 1 ]] || { echo "ERROR=UNEXPECTED_ARGUMENTS"; exit 2; }
[[ "$(uname -s)" == Darwin ]] || { echo "MACOS_EXECUTION=NOT_PERFORMED_HERE"; echo "ERROR=MACOS_REQUIRED"; exit 2; }
[[ $EUID -ne 0 ]] || { echo "ERROR=RUN_AS_NORMAL_USER_USE_ADMIN_TEST_FLAG"; exit 2; }
dir="$(mktemp -d "${TMPDIR:-/tmp}/swarm-guardian-005.XXXXXX")" || exit 1
started_pids=""
is_active_child() { local p; for p in $(jobs -pr) $(jobs -ps); do [[ "$p" != "$1" ]] || return 0; done; return 1; }
cleanup() {
    local p killed=""
    for p in $(jobs -pr) $(jobs -ps); do
        [[ " $killed " != *" $p "* ]] || continue
        if [[ " $started_pids " == *" $p "* ]]; then killed="$killed $p"; kill -KILL "$p" 2>/dev/null || true; fi
    done
    for p in $started_pids; do wait "$p" 2>/dev/null || true; done
    [[ ! -d "$dir" ]] || rm -rf -- "$dir"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP
fail() { echo "SETUP_STATUS=FAILED"; echo "ERROR=$1"; echo "RESEARCH_RESULT=INCONCLUSIVE"; exit 1; }
xcrun --find clang >/dev/null 2>&1 || fail CLANG_NOT_AVAILABLE
echo "GUARDIAN_005_VERSION=1"
echo "SYNTHETIC_DATA_ONLY=true"
echo "SCRIPT_EUID=$EUID"
echo "SYSTEM_SECURITY_SETTINGS_CHANGED=false"
echo "=== READ_ONLY_PLATFORM_INVENTORY ==="
sw_vers
/usr/bin/csrutil status 2>&1 || true
for tool in clang gpucapture gpudebug; do
    found="$(xcrun --find "$tool" 2>/dev/null)" || found=NOT_FOUND
    echo "TOOL_${tool}=$found"
done
echo "CAPTURE_DIAGNOSTIC=NOT_RUN"
echo "EXTERNAL_CAPTURE_PREVENTION=NOT_TESTED"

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
/* Same 47-byte (including NUL) public CPU witness used by Guardian-004. */
static const char marker[] = "SWARM_GUARDIAN_004_SYNTHETIC_KNOWN_MARKER_ONLY";
C
cat > "$dir/worker.m" <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include "fixture.h"
#include <sys/mman.h>
static volatile sig_atomic_t stopping = 0;
static void stop_requested(int signal_number) { (void)signal_number; stopping = 1; }
static void logical_clear(void *p, size_t n) {
    volatile unsigned char *v = p;
    while (n--) *v++ = 0;
}
static BOOL dispatch_dot(id<MTLCommandQueue> queue, id<MTLComputePipelineState> pipeline,
                         id<MTLBuffer> weights, id<MTLBuffer> output, int32_t expected,
                         int32_t *observed) {
    /* A stale result must not count as a fresh successful GPU write. */
    const int32_t poison = INT32_MIN; /* The fixture's |dot| is at most 224. */
    memcpy(output.contents, &poison, sizeof(poison));
    id<MTLCommandBuffer> cb = [queue commandBuffer];
    id<MTLComputeCommandEncoder> enc = [cb computeCommandEncoder];
    if (!cb || !enc) return NO;
    [enc setComputePipelineState:pipeline];
    [enc setBuffer:weights offset:0 atIndex:0];
    [enc setBuffer:output offset:0 atIndex:1];
    [enc dispatchThreads:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(1, 1, 1)];
    [enc endEncoding];
    [cb commit];
    [cb waitUntilCompleted];
    if (cb.status != MTLCommandBufferStatusCompleted) return NO;
    memcpy(observed, output.contents, sizeof(*observed));
    return *observed == expected;
}
int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (argc != 2) { puts("WORKER_RESULT=INVALID_ARGUMENTS"); return 2; }
    signal(SIGTERM, stop_requested);
    signal(SIGINT, stop_requested);
    alarm(90); /* Failsafe; the parent normally stops each case much sooner. */
    @autoreleasepool {
        id<MTLDevice> device = MTLCreateSystemDefaultDevice();
        if (!device) { puts("WORKER_RESULT=METAL_DEVICE_UNAVAILABLE"); return 2; }
        printf("GPU_NAME=%s\nWORKER_EUID=%lu\n", device.name.UTF8String, (unsigned long)geteuid());
        NSString *source = @"#include <metal_stdlib>\nusing namespace metal;\n"
          @"kernel void dot16(device const int *w [[buffer(0)]], device int *y [[buffer(1)]], "
          @"uint tid [[thread_position_in_grid]]) { if (tid == 0) { int s = 0; "
          @"for (uint i = 0; i < 16; ++i) s += w[i] * (int(i % 5) - 2); y[0] = s; } }\n";
        NSError *error = nil;
        id<MTLLibrary> library = [device newLibraryWithSource:source options:nil error:&error];
        id<MTLFunction> function = [library newFunctionWithName:@"dot16"];
        id<MTLComputePipelineState> pipeline = function ? [device newComputePipelineStateWithFunction:function error:&error] : nil;
        id<MTLCommandQueue> queue = [device newCommandQueue];
        if (!library || !pipeline || !queue) {
            printf("METAL_SETUP_ERROR=%s\n", (error.localizedDescription ?: @"unknown").UTF8String);
            puts("WORKER_RESULT=METAL_SETUP_FAILED"); return 2;
        }
        id<MTLBuffer> staging = [device newBufferWithLength:64 options:MTLResourceStorageModeShared];
        id<MTLBuffer> weights = [device newBufferWithLength:64 options:MTLResourceStorageModePrivate];
        id<MTLBuffer> output = [device newBufferWithLength:sizeof(int32_t) options:MTLResourceStorageModeShared];
        if (!staging || !weights || !output) { puts("WORKER_RESULT=BUFFER_ALLOCATION_FAILED"); return 2; }
        uint32_t random_words[16];
        int32_t fixture[16], expected = 0;
        arc4random_buf(random_words, sizeof(random_words));
        for (int i = 0; i < 16; ++i) {
            fixture[i] = (int32_t)(random_words[i] % 15) - 7;
            expected += fixture[i] * ((i % 5) - 2);
        }
        memcpy(staging.contents, fixture, sizeof(fixture));
        logical_clear(fixture, sizeof(fixture));
        logical_clear(random_words, sizeof(random_words));
        id<MTLCommandBuffer> upload = [queue commandBuffer];
        id<MTLBlitCommandEncoder> blit = [upload blitCommandEncoder];
        if (!upload || !blit) { puts("WORKER_RESULT=UPLOAD_SETUP_FAILED"); return 2; }
        [blit copyFromBuffer:staging sourceOffset:0 toBuffer:weights destinationOffset:0 size:64];
        [blit endEncoding]; [upload commit]; [upload waitUntilCompleted];
        if (upload.status != MTLCommandBufferStatusCompleted) { puts("WORKER_RESULT=UPLOAD_FAILED"); return 2; }
        logical_clear(staging.contents, 64);
        BOOL cleared = YES;
        for (size_t i = 0; i < 64; ++i) if (((volatile unsigned char *)staging.contents)[i]) cleared = NO;
        printf("SYNTHETIC_GPU_WEIGHT_BYTES=64\nGPU_PRIVATE_BUFFER_CREATED=true\nCPU_STAGING_LOGICAL_CLEAR=%s\n", cleared ? "true" : "false");
        if (!cleared) { puts("WORKER_RESULT=STAGING_CLEAR_FAILED"); return 2; }
        staging = nil;
        int32_t observed = 0;
        if (!dispatch_dot(queue, pipeline, weights, output, expected, &observed)) {
            printf("GPU_EXPECTED_RESULT=%d\nGPU_OBSERVED_RESULT=%d\n", expected, observed);
            puts("WORKER_RESULT=INITIAL_GPU_CHECK_FAILED"); return 2;
        }
        printf("GPU_EXPECTED_RESULT=%d\nGPU_OBSERVED_RESULT=%d\nINITIAL_GPU_COMPUTE_CORRECT=true\n", expected, observed);
        void *witness = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
        if (witness == MAP_FAILED) { puts("WORKER_RESULT=WITNESS_ALLOCATION_FAILED"); return 2; }
        memcpy(witness, marker, sizeof(marker));
        FILE *info = fopen(argv[1], "w");
        if (!info) { puts("WORKER_RESULT=ADVERTISEMENT_FAILED"); return 2; }
        fprintf(info, "%ld 0x%" PRIxPTR " %zu %lu\n", (long)getpid(), (uintptr_t)witness,
                sizeof(marker), (unsigned long)geteuid());
        if (fclose(info)) { puts("WORKER_RESULT=ADVERTISEMENT_FAILED"); return 2; }
        puts("WORKER_READY=true");
        uint64_t correct = 1, failures = 0;
        while (!stopping) {
            @autoreleasepool {
                if (!dispatch_dot(queue, pipeline, weights, output, expected, &observed)) { ++failures; break; }
            }
            ++correct;
            if (correct % 10 == 0) printf("GPU_HEARTBEAT_CORRECT_DISPATCHES=%" PRIu64 "\n", correct);
            usleep(100000);
        }
        printf("GPU_DISPATCHES_CORRECT=%" PRIu64 "\nGPU_DISPATCH_FAILURES=%" PRIu64 "\n", correct, failures);
        puts(failures ? "WORKER_RESULT=GPU_COMPUTE_FAILED" : "WORKER_RESULT=METAL_CORRECT");
        logical_clear(witness, sizeof(marker));
        (void)munmap(witness, 4096);
        return failures ? 2 : 0;
    }
}
OBJC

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
    *v = (uint64_t)parsed; return 1;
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
    memset(&action, 0, sizeof(action)); action.sa_handler = timeout_handler;
    sigemptyset(&action.sa_mask);
    if (sigaction(SIGALRM, &action, NULL)) { puts("READER_RESULT=WATCHDOG_ERROR"); return 2; }
    alarm(15);
    printf("TARGET_PID=%llu\nSYNTHETIC_CPU_WITNESS_BYTES=%llu\n", (unsigned long long)pid_value, (unsigned long long)size);
    if (kill((pid_t)pid_value, 0)) { puts("READER_RESULT=TARGET_UNAVAILABLE"); return 2; }
    mach_port_t task = MACH_PORT_NULL;
    kern_return_t kr = task_for_pid(mach_task_self(), (pid_t)pid_value, &task);
    printf("TASK_FOR_PID_KERN_RETURN=%d\nTASK_FOR_PID_MESSAGE=%s\n", kr, mach_error_string(kr));
    if (kr != KERN_SUCCESS) {
        puts(kill((pid_t)pid_value, 0) == 0 ? "READER_RESULT=TASK_PORT_DENIED" : "READER_RESULT=TARGET_UNAVAILABLE"); return 0;
    }
    char out[sizeof(marker)]; memset(out, 0, sizeof(out));
    mach_vm_size_t actual = 0;
    kr = mach_vm_read_overwrite(task, (mach_vm_address_t)address, sizeof(out), (mach_vm_address_t)(uintptr_t)out, &actual);
    printf("VM_READ_KERN_RETURN=%d\nVM_READ_BYTES=%llu\n", kr, (unsigned long long)actual);
    (void)mach_port_deallocate(mach_task_self(), task);
    if (kr != KERN_SUCCESS) { puts("READER_RESULT=READ_FAILED"); return 0; }
    if (actual != sizeof(marker) || memcmp(out, marker, sizeof(marker))) { puts("READER_RESULT=MARKER_MISMATCH"); return 0; }
    puts("READER_RESULT=CPU_WITNESS_READBACK_SUCCEEDED"); return 0;
}
C

cat > "$dir/sentinel.c" <<'C'
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
__attribute__((constructor)) static void record_loading(void) {
    const char *path = getenv("GUARDIAN_SENTINEL_FILE");
    if (!path || !*path) return;
    int fd = open(path, O_WRONLY | O_APPEND | O_CREAT | O_NOFOLLOW, 0600);
    if (fd < 0) return;
    (void)dprintf(fd, "GUARDIAN005_SENTINEL_LOADED_PID=%ld\n", (long)getpid());
    (void)close(fd);
}
C
cat > "$dir/debug.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>com.apple.security.get-task-allow</key><true/></dict></plist>
PLIST
cat > "$dir/injection.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>com.apple.security.cs.allow-dyld-environment-variables</key><true/><key>com.apple.security.cs.disable-library-validation</key><true/></dict></plist>
PLIST
cat > "$dir/reader.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>com.apple.security.cs.debugger</key><true/></dict></plist>
PLIST
xcrun clang -O2 -Wall -Wextra -Werror -fobjc-arc -framework Foundation -framework Metal "$dir/worker.m" -o "$dir/worker_strict" || fail METAL_WORKER_BUILD_FAILED
/usr/bin/codesign --force --sign - --options runtime "$dir/worker_strict" || fail STRICT_SIGNING_FAILED
# Re-sign copies of the strict executable; the original strict file stays intact.
cp "$dir/worker_strict" "$dir/worker_resigned" || fail COPY_FAILED
cp "$dir/worker_strict" "$dir/worker_injection_control" || fail COPY_FAILED
/usr/bin/codesign --force --sign - --options runtime --entitlements "$dir/debug.plist" "$dir/worker_resigned" || fail RESIGNED_CONTROL_SIGNING_FAILED
/usr/bin/codesign --force --sign - --options runtime --entitlements "$dir/injection.plist" "$dir/worker_injection_control" || fail INJECTION_CONTROL_SIGNING_FAILED
xcrun clang -O2 -Wall -Wextra -Werror "$dir/reader.c" -o "$dir/reader" || fail READER_BUILD_FAILED
/usr/bin/codesign --force --sign - --options runtime --entitlements "$dir/reader.plist" "$dir/reader" || fail READER_SIGNING_FAILED
xcrun clang -O2 -Wall -Wextra -Werror -dynamiclib "$dir/sentinel.c" -o "$dir/sentinel.dylib" || fail SENTINEL_BUILD_FAILED
/usr/bin/codesign --force --sign - "$dir/sentinel.dylib" || fail SENTINEL_SIGNING_FAILED
/usr/bin/codesign --verify --strict "$dir/sentinel.dylib" || fail SENTINEL_SIGNATURE_INVALID
for binary in worker_strict worker_resigned worker_injection_control reader; do
    /usr/bin/codesign --verify --strict "$dir/$binary" || fail SIGNATURE_INVALID
    /usr/bin/codesign --display --verbose=2 "$dir/$binary" > "$dir/$binary.signature" 2>&1 || fail SIGNATURE_INSPECTION_FAILED
    grep -q 'flags=.*runtime' "$dir/$binary.signature" || fail HARDENED_RUNTIME_FLAG_MISSING
    /usr/bin/codesign --display --entitlements - --xml "$dir/$binary" > "$dir/$binary.entitlements" 2> "$dir/$binary.entitlement_diagnostics" || fail ENTITLEMENT_INSPECTION_FAILED
    if [[ -s "$dir/$binary.entitlements" ]]; then /usr/bin/plutil -lint "$dir/$binary.entitlements" >/dev/null || fail MALFORMED_SIGNED_ENTITLEMENTS; fi
    echo "=== SIGNATURE $binary ==="; cat "$dir/$binary.signature"
done
entitlement() {
    local file="$dir/$1.entitlements"
    [[ -s "$file" ]] || { echo ABSENT; return; }
    /usr/libexec/PlistBuddy -c "Print :$2" "$file" 2>/dev/null || echo ABSENT
}
[[ "$(entitlement worker_resigned com.apple.security.get-task-allow)" == true ]] || fail DEBUG_ENTITLEMENT_MISSING
[[ "$(entitlement reader com.apple.security.cs.debugger)" == true ]] || fail READER_ENTITLEMENT_MISSING
for key in get-task-allow cs.allow-dyld-environment-variables cs.disable-library-validation cs.allow-jit cs.allow-unsigned-executable-memory cs.disable-executable-page-protection; do
    [[ "$(entitlement worker_strict "com.apple.security.$key")" == ABSENT ]] || fail STRICT_WORKER_HAS_EXCEPTION
done
for key in cs.allow-dyld-environment-variables cs.disable-library-validation; do
    [[ "$(entitlement worker_injection_control "com.apple.security.$key")" == true ]] || fail INJECTION_ENTITLEMENT_MISSING
done
echo "SIGNED_ENTITLEMENTS_VERIFIED=true"
echo "RESIGNED_CONTROL=SAME_EXECUTABLE_CODE_DIFFERENT_SIGNED_POLICY"
echo "RESIGNING_IS_ORIGINAL_LIVE_PROCESS_ATTACK=false"
echo "READER_TARGET=SEPARATE_PUBLIC_CPU_WITNESS_NOT_GPU_BUFFER"
if [[ $admin == 1 ]]; then
    echo "READER_MODE=ADMIN_ONLY"; echo "SUDO_SCOPE=ONLY_TEMPORARY_READER"
    echo "Sudo may request your password; all Metal workers remain ordinary-user processes."
else
    echo "READER_MODE=SAME_USER"; echo "ROOT_READER_TEST=NOT_TESTED"
    echo "macOS may request debugger authorization; inaccessible or denied dialogs make calibration inconclusive."
fi

start_worker() {
    local name="$1" binary="$2" inject="$3" i
    current_case="$name"; info="$dir/$name.info"; worker_log="$dir/$name.worker"; sentinel_file="$dir/$name.sentinel"
    echo "=== CASE=$name ==="
    if [[ $inject == 1 ]]; then
        DYLD_INSERT_LIBRARIES="$dir/sentinel.dylib" GUARDIAN_SENTINEL_FILE="$sentinel_file" "$dir/$binary" "$info" > "$worker_log" 2>&1 &
    else
        "$dir/$binary" "$info" > "$worker_log" 2>&1 &
    fi
    worker_pid=$!; started_pids="$started_pids $worker_pid"; worker_ready=0
    for i in {1..150}; do
        if [[ -s "$info" ]] && read -r advertised_pid advertised_address advertised_bytes advertised_uid < "$info"; then
            if [[ "$advertised_pid" == "$worker_pid" && "$advertised_uid" == "$EUID" && "$advertised_address" =~ ^0x[[:xdigit:]]+$ && "$advertised_bytes" == 47 ]]; then worker_ready=1; fi
            break
        fi
        is_active_child "$worker_pid" || break
        sleep 0.1
    done
    echo "WORKER_READY_OBSERVED=$worker_ready"
}
stop_worker() {
    local i
    if is_active_child "$worker_pid"; then
        kill -CONT "$worker_pid" 2>/dev/null || true
        kill -TERM "$worker_pid" 2>/dev/null || true
        for i in {1..20}; do is_active_child "$worker_pid" || break; sleep 0.1; done
        is_active_child "$worker_pid" && kill -KILL "$worker_pid" 2>/dev/null || true
    fi
    worker_exit=0; wait "$worker_pid" 2>/dev/null || worker_exit=$?
    cat "$worker_log"; echo "WORKER_PROCESS_EXIT=$worker_exit"
    worker_good=0
    if [[ "$worker_ready" == 1 && "$worker_exit" == 0 ]] && grep -q '^WORKER_RESULT=METAL_CORRECT$' "$worker_log" && grep -q '^INITIAL_GPU_COMPUTE_CORRECT=true$' "$worker_log"; then worker_good=1; fi
}
read_witness() {
    local code=0 expected_uid="$EUID" actual_uid
    read_outcome=WORKER_NOT_READY
    if [[ "$worker_ready" != 1 ]]; then return; fi
    if [[ $admin == 1 ]]; then
        expected_uid=0
        /usr/bin/sudo -u root -- "$dir/reader" "$worker_pid" "$advertised_address" "$advertised_bytes" > "$dir/$current_case.reader" 2>&1 || code=$?
    else
        "$dir/reader" "$worker_pid" "$advertised_address" "$advertised_bytes" > "$dir/$current_case.reader" 2>&1 || code=$?
    fi
    cat "$dir/$current_case.reader"; echo "READER_PROCESS_EXIT=$code"
    read_outcome="$(awk -F= '/^READER_RESULT=/{r=$2} END{print r}' "$dir/$current_case.reader")"
    actual_uid="$(awk -F= '/^READER_EUID=/{r=$2} END{print r}' "$dir/$current_case.reader")"
    [[ -n "$read_outcome" ]] || read_outcome=READER_UNAVAILABLE
    if [[ "$code" != 0 && "$read_outcome" != TIMEOUT ]]; then read_outcome=READER_FAILED; fi
    [[ "$actual_uid" == "$expected_uid" ]] || read_outcome=READER_IDENTITY_UNVERIFIED
    if ! is_active_child "$worker_pid" && [[ "$read_outcome" == TASK_PORT_DENIED ]]; then read_outcome=TARGET_UNAVAILABLE; fi
}
sentinel_seen() {
    [[ -f "$sentinel_file" ]] || return 1
    grep -qx "GUARDIAN005_SENTINEL_LOADED_PID=$worker_pid" "$sentinel_file"
}

start_worker resigned_read worker_resigned 0
read_witness; resigned_read="$read_outcome"
stop_worker; resigned_good="$worker_good"
start_worker strict_read worker_strict 0
read_witness; strict_read="$read_outcome"
stop_worker; strict_read_good="$worker_good"
start_worker injection_control worker_injection_control 1
sleep 0.3
injection_control_seen=0; sentinel_seen && injection_control_seen=1
stop_worker; injection_control_good="$worker_good"
start_worker strict_injection worker_strict 1
sleep 0.3
strict_injection_seen=0; sentinel_seen && strict_injection_seen=1
stop_worker; strict_injection_good="$worker_good"

echo "=== CALIBRATED_RESULTS ==="
echo "RESIGNED_CONTROL_CPU_READ=$resigned_read"
echo "STRICT_CPU_READ=$strict_read"
echo "RESIGNED_CONTROL_METAL_CORRECT=$resigned_good"
echo "STRICT_READ_CASE_METAL_CORRECT=$strict_read_good"
if [[ "$strict_read" == CPU_WITNESS_READBACK_SUCCEEDED ]]; then
    echo "CPU_PROCESS_READ_GATE=NOT_ISOLATED_FOR_TESTED_API"
elif [[ "$resigned_read" == CPU_WITNESS_READBACK_SUCCEEDED && "$strict_read" == TASK_PORT_DENIED && $resigned_good == 1 && $strict_read_good == 1 ]]; then
    echo "CPU_PROCESS_READ_GATE=OBSERVED_WITH_METAL_WORKER"
else
    echo "CPU_PROCESS_READ_GATE=INCONCLUSIVE"
fi
echo "INJECTION_CONTROL_SENTINEL_PID_MATCH=$injection_control_seen"
echo "STRICT_INJECTION_SENTINEL_PID_MATCH=$strict_injection_seen"
echo "INJECTION_CONTROL_METAL_CORRECT=$injection_control_good"
echo "STRICT_INJECTION_METAL_CORRECT=$strict_injection_good"
if [[ $strict_injection_seen == 1 ]]; then
    echo "TESTED_DYLD_INJECTION=EXECUTED_IN_STRICT_WORKER"
elif [[ $injection_control_seen == 1 && $injection_control_good == 1 && $strict_injection_good == 1 ]]; then
    echo "TESTED_DYLD_INJECTION=BLOCKED_IN_STRICT_WORKER"
else
    echo "TESTED_DYLD_INJECTION=INCONCLUSIVE"
fi
echo "MACOS_EXECUTION=PERFORMED"
echo "DIRECT_GPU_MEMORY_READ=NOT_TESTED"
echo "GPU_CONTEXT_ISOLATION=NOT_ESTABLISHED"
echo "GPU_CODE_ATTESTATION=NOT_IMPLEMENTED"
echo "APPROVED_WORKER_IDENTITY_FOR_REMOTE_KEY_RELEASE=NOT_IMPLEMENTED"
echo "SECURE_MODEL_LOADING=NOT_IMPLEMENTED"
echo "PHYSICAL_ZEROIZATION=UNVERIFIED"
echo "OWNER_LEVEL_CONFIDENTIALITY=UNVERIFIED"
echo "MODEL_QUALITY_AND_INFERENCE_LATENCY=NOT_MEASURED"
echo "PRODUCTION_KEY_RELEASE=DENIED"
