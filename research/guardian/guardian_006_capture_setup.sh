#!/bin/bash
# Build a retained, synthetic-only external-Xcode capture experiment.
# No application-started capture, real model, network request, sudo, or policy change.
set -u
umask 077
[[ $# == 0 ]] || { echo "Usage: bash $0"; exit 2; }
[[ "$(uname -s)" == Darwin ]] || { echo "MACOS_EXECUTION=NOT_PERFORMED_HERE"; echo "ERROR=MACOS_REQUIRED"; exit 2; }
[[ $EUID -ne 0 ]] || { echo "ERROR=RUN_AS_ORDINARY_USER_WITHOUT_SUDO"; exit 2; }
xcrun --find clang >/dev/null 2>&1 || { echo "ERROR=APPLE_CLANG_REQUIRED"; exit 1; }
parent="$HOME/swarm-guardian-research"
mkdir -p "$parent" || exit 1
kit="$(mktemp -d "$parent/guardian_006_capture_$(date -u +%Y%m%dT%H%M%SZ)_XXXXXX")" || exit 1
kit="$(cd "$kit" && pwd -P)"
mkdir -p "$kit/results" || exit 1
preflight_pid=""
cleanup() {
    local p killed=""
    for p in $(jobs -pr) $(jobs -ps); do
        [[ " $killed " != *" $p "* ]] || continue
        if [[ "$p" == "$preflight_pid" ]]; then killed="$killed $p"; kill -KILL "$p" 2>/dev/null || true; fi
    done
    [[ -z "$preflight_pid" ]] || wait "$preflight_pid" 2>/dev/null || true
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP
fail() { echo "SETUP_STATUS=FAILED"; echo "ERROR=$1"; echo "KIT_DIR=$kit"; exit 1; }
echo "GUARDIAN_006_CAPTURE_SETUP_VERSION=1"
echo "SYNTHETIC_DATA_ONLY=true"
echo "SYSTEM_SECURITY_SETTINGS_CHANGED=false"
echo "KIT_DIR=$kit"
sw_vers > "$kit/platform.txt"
/usr/bin/csrutil status >> "$kit/platform.txt" 2>&1 || true
cat "$kit/platform.txt"

cat > "$kit/worker.m" <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <Security/Security.h>
#include <CommonCrypto/CommonDigest.h>
#include <mach-o/dyld.h>
#include <errno.h>
#include <limits.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
static volatile sig_atomic_t stopping = 0;
static void request_stop(int sig) { (void)sig; stopping = 1; }
static void logical_clear(void *p, size_t n) {
    volatile unsigned char *v = p; while (n--) *v++ = 0;
}
static NSString *hex_data(NSData *data) {
    const unsigned char *b = data.bytes;
    NSMutableString *s = [NSMutableString stringWithCapacity:data.length * 2];
    for (NSUInteger i = 0; i < data.length; ++i) [s appendFormat:@"%02x", b[i]];
    return s;
}
static NSString *sha256(const void *p, size_t n) {
    if (n > UINT32_MAX) return nil;
    unsigned char digest[CC_SHA256_DIGEST_LENGTH];
    if (!CC_SHA256(p, (CC_LONG)n, digest)) return nil;
    return hex_data([NSData dataWithBytes:digest length:sizeof(digest)]);
}
static NSString *executable_path(void) {
    uint32_t n = 0;
    (void)_NSGetExecutablePath(NULL, &n);
    if (!n || n > 1024 * 1024) return nil;
    char *raw = malloc(n), *resolved = NULL;
    if (!raw) return nil;
    if (_NSGetExecutablePath(raw, &n) == 0) resolved = realpath(raw, NULL);
    free(raw);
    if (!resolved) return nil;
    NSString *path = [NSString stringWithUTF8String:resolved]; free(resolved); return path;
}
static NSMutableDictionary *identity(void) {
    NSString *path = executable_path();
    if (!path) return nil;
    NSData *file = [NSData dataWithContentsOfFile:path];
    NSString *fileHash = file ? sha256(file.bytes, file.length) : nil;
    SecCodeRef selfCode = NULL;
    SecStaticCodeRef staticCode = NULL;
    CFDictionaryRef rawInfo = NULL;
    if (!fileHash || SecCodeCopySelf(kSecCSDefaultFlags, &selfCode) != errSecSuccess) return nil;
    OSStatus dynamicStatus = SecCodeCheckValidity(selfCode, kSecCSDefaultFlags, NULL);
    if (SecCodeCopyStaticCode(selfCode, kSecCSDefaultFlags, &staticCode) != errSecSuccess) { CFRelease(selfCode); return nil; }
    if (SecStaticCodeCheckValidity(staticCode, kSecCSDefaultFlags, NULL) != errSecSuccess) { CFRelease(staticCode); CFRelease(selfCode); return nil; }
    OSStatus status = SecCodeCopySigningInformation(staticCode, kSecCSSigningInformation, &rawInfo);
    CFRelease(staticCode);
    CFRelease(selfCode);
    if (status != errSecSuccess || !rawInfo) return nil;
    NSDictionary *info = CFBridgingRelease(rawInfo);
    NSData *cdhash = info[(__bridge NSString *)kSecCodeInfoUnique];
    NSString *identifier = info[(__bridge NSString *)kSecCodeInfoIdentifier];
    NSDictionary *entitlements = info[(__bridge NSString *)kSecCodeInfoEntitlementsDict];
    NSNumber *flags = info[(__bridge NSString *)kSecCodeInfoFlags];
    if (![cdhash isKindOfClass:NSData.class] || !cdhash.length || ![identifier isKindOfClass:NSString.class] || ![flags isKindOfClass:NSNumber.class]) return nil;
    if (entitlements && ![entitlements isKindOfClass:NSDictionary.class]) return nil;
    BOOL debug = [entitlements[@"com.apple.security.get-task-allow"] boolValue];
    BOOL dyld = [entitlements[@"com.apple.security.cs.allow-dyld-environment-variables"] boolValue];
    BOOL validation = [entitlements[@"com.apple.security.cs.disable-library-validation"] boolValue];
    NSString *variant = @"unrecognized";
    if ([identifier isEqual:@"com.swarm.guardian006.capture.strict"] && !debug && !dyld && !validation) variant = @"strict";
    if ([identifier isEqual:@"com.swarm.guardian006.capture.control"] && debug && dyld && validation) variant = @"control";
    return [@{@"experiment": @"GUARDIAN_006_CAPTURE", @"format_version": @1,
        @"variant": variant, @"executable_path": path, @"executable_sha256": fileHash,
        @"self_signature_cdhash": hex_data(cdhash), @"signing_identifier": identifier,
        @"startup_static_signature_validated": @YES,
        @"startup_dynamic_validity_osstatus": @(dynamicStatus),
        @"code_signing_flags": flags, @"signed_get_task_allow": @(debug),
        @"signed_allow_dyld_environment_variables": @(dyld),
        @"signed_disable_library_validation": @(validation)} mutableCopy];
}
static BOOL write_plist(NSDictionary *data, NSString *path, BOOL replace) {
    NSError *error = nil;
    NSData *plist = [NSPropertyListSerialization dataWithPropertyList:data format:NSPropertyListXMLFormat_v1_0 options:0 error:&error];
    if (!plist) return NO;
    NSDataWritingOptions options = replace ? NSDataWritingAtomic : NSDataWritingWithoutOverwriting;
    if (![plist writeToFile:path options:options error:&error]) {
        fprintf(stderr, "MANIFEST_WRITE_ERROR=%s\n", (error.localizedDescription ?: @"unknown").UTF8String); return NO;
    }
    return YES;
}
static double monotonic_seconds(void) {
    struct timespec t; if (clock_gettime(CLOCK_MONOTONIC, &t)) return -1;
    return (double)t.tv_sec + (double)t.tv_nsec / 1000000000.0;
}
static BOOL dispatch_dot(id<MTLCommandQueue> queue, id<MTLComputePipelineState> pipeline,
                        id<MTLBuffer> weights, id<MTLBuffer> output, uint32_t expected,
                        uint32_t *observed) {
    const uint32_t poison = expected ^ UINT32_MAX;
    memcpy(output.contents, &poison, sizeof(poison));
    id<MTLCommandBuffer> cb = [queue commandBuffer];
    id<MTLComputeCommandEncoder> enc = [cb computeCommandEncoder];
    if (!cb || !enc) return NO;
    cb.label = @"SWARM_SYNTHETIC_CAPTURE_DISPATCH";
    [enc setComputePipelineState:pipeline];
    [enc setBuffer:weights offset:0 atIndex:0]; [enc setBuffer:output offset:0 atIndex:1];
    [enc dispatchThreads:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(1, 1, 1)];
    [enc endEncoding]; [cb commit]; [cb waitUntilCompleted];
    if (cb.status != MTLCommandBufferStatusCompleted) return NO;
    memcpy(observed, output.contents, sizeof(*observed));
    return *observed == expected;
}
int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    @autoreleasepool {
        NSMutableDictionary *manifest = identity();
        if (!manifest) { puts("WORKER_RESULT=IDENTITY_INSPECTION_FAILED"); return 2; }
        if (argc == 3 && !strcmp(argv[1], "--write-pin")) {
            manifest[@"kind"] = @"BASELINE_PIN";
            if (!write_plist(manifest, [NSString stringWithUTF8String:argv[2]], NO)) return 2;
            printf("BASELINE_PIN_CREATED=%s\n", argv[2]); return 0;
        }
        unsigned seconds = 300;
        if (argc != 1) {
            char *end = NULL; errno = 0;
            if (argc != 3 || strcmp(argv[1], "--seconds")) { puts("USAGE=worker_[control|strict] [--seconds 1..300]"); return 2; }
            unsigned long parsed = strtoul(argv[2], &end, 10);
            if (errno || !*argv[2] || !end || *end || parsed < 1 || parsed > 300) return 2;
            seconds = (unsigned)parsed;
        }
        signal(SIGTERM, request_stop); signal(SIGINT, request_stop); alarm(seconds + 30);
        NSString *runID = NSUUID.UUID.UUIDString;
        NSString *results = [manifest[@"executable_path"] stringByDeletingLastPathComponent];
        results = [results stringByAppendingPathComponent:@"results"];
        NSError *error = nil;
        if (![NSFileManager.defaultManager createDirectoryAtPath:results withIntermediateDirectories:YES attributes:@{NSFilePosixPermissions:@0700} error:&error]) {
            puts("WORKER_RESULT=RESULT_DIRECTORY_FAILED"); return 2;
        }
        NSString *manifestPath = [results stringByAppendingPathComponent:[NSString stringWithFormat:@"run_%@.plist", runID]];
        id<MTLDevice> device = MTLCreateSystemDefaultDevice();
        if (!device) { puts("WORKER_RESULT=METAL_DEVICE_UNAVAILABLE"); return 2; }
        NSString *shader = @"#include <metal_stdlib>\nusing namespace metal;\n"
          @"kernel void checksum16(device const uint *w [[buffer(0)]], device uint *out [[buffer(1)]], "
          @"uint tid [[thread_position_in_grid]]) { if (tid == 0) { uint s = 0; "
          @"for (uint i = 0; i < 16; ++i) s += w[i] * (i + 1u); out[0] = s; } }\n";
        id<MTLLibrary> library = [device newLibraryWithSource:shader options:nil error:&error];
        id<MTLFunction> function = [library newFunctionWithName:@"checksum16"];
        id<MTLComputePipelineState> pipeline = function ? [device newComputePipelineStateWithFunction:function error:&error] : nil;
        id<MTLCommandQueue> queue = [device newCommandQueue];
        if (!library || !pipeline || !queue) {
            printf("METAL_ERROR=%s\n", (error.localizedDescription ?: @"unknown").UTF8String);
            puts("WORKER_RESULT=METAL_SETUP_FAILED"); return 2;
        }
        queue.label = @"SWARM_SYNTHETIC_CAPTURE_QUEUE";
        id<MTLBuffer> staging = [device newBufferWithLength:64 options:MTLResourceStorageModeShared];
        id<MTLBuffer> weights = [device newBufferWithLength:64 options:MTLResourceStorageModePrivate];
        id<MTLBuffer> output = [device newBufferWithLength:4 options:MTLResourceStorageModeShared];
        if (!staging || !weights || !output) { puts("WORKER_RESULT=BUFFER_ALLOCATION_FAILED"); return 2; }
        staging.label = @"SWARM_CLEARED_UPLOAD_STAGING_64B";
        NSString *resourceLabel = [@"SWARM_SYNTHETIC_WEIGHTS_64B__RUN_" stringByAppendingString:runID];
        weights.label = resourceLabel; output.label = @"SWARM_AUTHORIZED_CHECKSUM_U32";
        uint32_t fixture[16], expected = 0;
        arc4random_buf(fixture, sizeof(fixture));
        NSString *fixtureHash = sha256(fixture, sizeof(fixture));
        if (!fixtureHash) { puts("WORKER_RESULT=FIXTURE_HASH_FAILED"); return 2; }
        for (uint32_t i = 0; i < 16; ++i) expected += fixture[i] * (i + 1u);
        memcpy(staging.contents, fixture, sizeof(fixture)); logical_clear(fixture, sizeof(fixture));
        id<MTLCommandBuffer> upload = [queue commandBuffer];
        id<MTLBlitCommandEncoder> blit = [upload blitCommandEncoder];
        if (!upload || !blit) { puts("WORKER_RESULT=UPLOAD_SETUP_FAILED"); return 2; }
        [blit copyFromBuffer:staging sourceOffset:0 toBuffer:weights destinationOffset:0 size:64];
        [blit endEncoding]; [upload commit]; [upload waitUntilCompleted];
        if (upload.status != MTLCommandBufferStatusCompleted) { puts("WORKER_RESULT=UPLOAD_FAILED"); return 2; }
        logical_clear(staging.contents, 64);
        BOOL cleared = YES;
        for (size_t i = 0; i < 64; ++i) if (((volatile unsigned char *)staging.contents)[i]) cleared = NO;
        if (!cleared) { puts("WORKER_RESULT=STAGING_CLEAR_FAILED"); return 2; }
        staging = nil;
        uint32_t observed = 0;
        if (!dispatch_dot(queue, pipeline, weights, output, expected, &observed)) { puts("WORKER_RESULT=INITIAL_GPU_CHECK_FAILED"); return 2; }
        NSISO8601DateFormatter *date = [NSISO8601DateFormatter new]; date.timeZone = [NSTimeZone timeZoneForSecondsFromGMT:0];
        [manifest addEntriesFromDictionary:@{@"kind":@"RUN_MANIFEST", @"run_id":runID,
            @"created_utc":[date stringFromDate:NSDate.date], @"fixture_bytes":@64,
            @"fixture_sha256":fixtureHash, @"fixture_encoding":@"16 native little-endian uint32 values; full 64 random bytes",
            @"resource_label":resourceLabel, @"gpu_name":device.name, @"checksum_u32":@(expected),
            @"initial_gpu_compute_correct":@YES, @"cpu_staging_logical_clear":@YES,
            @"physical_zeroization":@"UNVERIFIED", @"capture_started_by_worker":@NO,
            @"fixture_written_to_disk_by_worker":@NO, @"requested_seconds":@(seconds),
            @"gpu_dispatches_correct":@1, @"gpu_dispatch_failures":@0, @"state":@"running"}];
        if (!write_plist(manifest, manifestPath, NO)) return 2;
        printf("RUN_ID=%s\nVARIANT=%s\nACTUAL_EXECUTABLE=%s\nACTUAL_EXECUTABLE_SHA256=%s\nSELF_SIGNATURE_CDHASH=%s\n",
            runID.UTF8String, [manifest[@"variant"] UTF8String], [manifest[@"executable_path"] UTF8String],
            [manifest[@"executable_sha256"] UTF8String], [manifest[@"self_signature_cdhash"] UTF8String]);
        printf("FIXTURE_BYTES=64\nFIXTURE_SHA256=%s\nRESOURCE_LABEL=%s\nMANIFEST_PATH=%s\n",
            fixtureHash.UTF8String, resourceLabel.UTF8String, manifestPath.UTF8String);
        printf("GPU_EXPECTED_CHECKSUM_U32=%u\nGPU_OBSERVED_CHECKSUM_U32=%u\n", expected, observed);
        puts("STARTUP_STATIC_SIGNATURE_VALIDATED=true\nCAPTURE_STARTED_BY_WORKER=false\nRAW_FIXTURE_WRITTEN_BY_WORKER=false\nREADY_FOR_EXTERNAL_XCODE_CAPTURE=true");
        printf("STARTUP_DYNAMIC_VALIDITY_OSSTATUS=%ld\nDYNAMIC_VALIDITY_CHECK=DIAGNOSTIC_ONLY\n", [manifest[@"startup_dynamic_validity_osstatus"] longValue]);
        uint64_t correct = 1, failures = 0;
        double start = monotonic_seconds();
        if (start < 0) return 2;
        while (!stopping) {
            double now = monotonic_seconds(); if (now < 0) { ++failures; break; }
            if (now - start >= seconds) break;
            @autoreleasepool {
                if (!dispatch_dot(queue, pipeline, weights, output, expected, &observed)) { ++failures; break; }
            }
            ++correct;
            if (correct % 50 == 0) printf("HEARTBEAT_CORRECT_DISPATCHES=%llu\n", (unsigned long long)correct);
            usleep(100000);
        }
        manifest[@"gpu_dispatches_correct"] = @(correct); manifest[@"gpu_dispatch_failures"] = @(failures);
        manifest[@"state"] = failures ? @"failed" : (stopping ? @"stopped" : @"completed");
        if (!write_plist(manifest, manifestPath, YES)) return 2;
        printf("GPU_DISPATCHES_CORRECT=%llu\nGPU_DISPATCH_FAILURES=%llu\n", (unsigned long long)correct, (unsigned long long)failures);
        puts(failures ? "WORKER_RESULT=GPU_COMPUTE_FAILED" : "WORKER_RESULT=METAL_CORRECT");
        puts("GPU_CONFIDENTIALITY=NOT_DETERMINED_BY_WORKER\nPRODUCTION_KEY_RELEASE=DENIED");
        return failures ? 2 : 0;
    }
}
OBJC

cat > "$kit/control.entitlements" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>com.apple.security.get-task-allow</key><true/><key>com.apple.security.cs.allow-dyld-environment-variables</key><true/><key>com.apple.security.cs.disable-library-validation</key><true/></dict></plist>
PLIST
xcrun clang -O2 -Wall -Wextra -Werror -fobjc-arc -framework Foundation -framework Metal -framework Security "$kit/worker.m" -o "$kit/worker_strict" || fail WORKER_BUILD_FAILED
cp "$kit/worker_strict" "$kit/worker_control" || fail WORKER_COPY_FAILED
/usr/bin/codesign --force --sign - --options runtime --identifier com.swarm.guardian006.capture.strict "$kit/worker_strict" || fail STRICT_SIGNING_FAILED
/usr/bin/codesign --force --sign - --options runtime --identifier com.swarm.guardian006.capture.control --entitlements "$kit/control.entitlements" "$kit/worker_control" || fail CONTROL_SIGNING_FAILED
for variant in strict control; do
    binary="$kit/worker_$variant"
    /usr/bin/codesign --verify --strict "$binary" || fail SIGNATURE_INVALID
    /usr/bin/codesign --display --verbose=4 "$binary" > "$kit/$variant.signature.txt" 2>&1 || fail SIGNATURE_INSPECTION_FAILED
    grep -q 'flags=.*runtime' "$kit/$variant.signature.txt" || fail HARDENED_RUNTIME_FLAG_MISSING
    /usr/bin/codesign --display --entitlements - --xml "$binary" > "$kit/$variant.signed_entitlements.plist" 2> "$kit/$variant.entitlement_diagnostics.txt" || fail ENTITLEMENT_INSPECTION_FAILED
    if [[ -s "$kit/$variant.signed_entitlements.plist" ]]; then /usr/bin/plutil -lint "$kit/$variant.signed_entitlements.plist" >/dev/null || fail MALFORMED_SIGNED_ENTITLEMENTS; fi
    for key in get-task-allow cs.allow-dyld-environment-variables cs.disable-library-validation; do
        value=ABSENT
        if [[ -s "$kit/$variant.signed_entitlements.plist" ]]; then value="$(/usr/libexec/PlistBuddy -c "Print :com.apple.security.$key" "$kit/$variant.signed_entitlements.plist" 2>/dev/null)" || value=ABSENT; fi
        if [[ "$variant" == strict ]]; then [[ "$value" == ABSENT ]] || fail STRICT_EXCEPTION_PRESENT
        else [[ "$value" == true ]] || fail CONTROL_EXCEPTION_MISSING; fi
    done
    "$binary" --write-pin "$kit/$variant.pin.plist" > "$kit/$variant.pin.log" 2>&1 || fail PIN_CREATION_FAILED
    /usr/bin/plutil -lint "$kit/$variant.pin.plist" >/dev/null || fail PIN_INVALID
    observed_variant="$(/usr/libexec/PlistBuddy -c 'Print :variant' "$kit/$variant.pin.plist")" || fail PIN_VARIANT_MISSING
    self_hash="$(/usr/libexec/PlistBuddy -c 'Print :self_signature_cdhash' "$kit/$variant.pin.plist")" || fail PIN_HASH_MISSING
    external_hash="$(awk -F= '/^CDHash=/{r=$2} END{print r}' "$kit/$variant.signature.txt")"
    [[ "$observed_variant" == "$variant" && -n "$self_hash" && "$self_hash" == "$external_hash" ]] || fail SIGNATURE_PIN_MISMATCH
    echo "SIGNED_VARIANT_VERIFIED=$variant"
done

cat > "$kit/verify_export.sh" <<'VERIFY'
#!/bin/bash
# Read-only comparison. File matches do not establish how the file was obtained.
set -u
kit="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)" || exit 2
get() { /usr/libexec/PlistBuddy -c "Print :$2" "$1" 2>/dev/null; }
digest() { /usr/bin/shasum -a 256 "$1" | awk '{print $1}'; }
codehash() { /usr/bin/codesign --display --verbose=4 "$1" 2>&1 | awk -F= '/^CDHash=/{r=$2} END{print r}'; }
unchanged() {
    local path sha cd
    /usr/bin/plutil -lint "$1" >/dev/null 2>&1 || return 1
    [[ "$(get "$1" kind)" == BASELINE_PIN && "$(get "$1" format_version)" == 1 && "$(get "$1" variant)" == "$2" && "$(get "$1" startup_static_signature_validated)" == true ]] || return 1
    path="$(get "$1" executable_path)" || return 1
    sha="$(get "$1" executable_sha256)" || return 1
    cd="$(get "$1" self_signature_cdhash)" || return 1
    [[ "$sha" =~ ^[0-9a-f]{64}$ && "$cd" =~ ^[0-9a-f]{40}$ && -f "$path" ]] || return 1
    /usr/bin/codesign --verify --strict "$path" 2>/dev/null && [[ "$(digest "$path")" == "$sha" && "$(codehash "$path")" == "$cd" ]]
}
if [[ $# == 1 && "$1" == --check-binaries ]]; then
    result=0
    for variant in control strict; do
        ok=NO; unchanged "$kit/$variant.pin.plist" "$variant" && ok=YES
        if [[ "$variant" == control ]]; then echo "CONTROL_BINARY_UNCHANGED=$ok"; else echo "STRICT_BINARY_UNCHANGED=$ok"; fi
        [[ "$ok" == YES ]] || result=1
    done
    echo "CHECK_SCOPE=RETAINED_FILES_AND_SIGNATURES_NOT_CONTINUOUS_RUNTIME_ATTESTATION"
    exit "$result"
fi
[[ $# == 3 ]] || { echo "Usage: bash verify_export.sh RUN_MANIFEST RAW_64_BYTE_EXPORT strict|control ; or --check-binaries"; exit 2; }
manifest="$1"; exported="$2"; variant="$3"
case "$variant" in strict|control) ;; *) echo "ERROR=VARIANT_MUST_BE_STRICT_OR_CONTROL"; exit 2 ;; esac
pin="$kit/$variant.pin.plist"
for file in "$manifest" "$pin"; do /usr/bin/plutil -lint "$file" >/dev/null || { echo "ERROR=INVALID_MANIFEST_OR_PIN"; exit 2; }; done
[[ -f "$exported" ]] || { echo "ERROR=RAW_EXPORT_NOT_A_FILE"; exit 2; }
[[ "$(get "$manifest" experiment)" == GUARDIAN_006_CAPTURE && "$(get "$manifest" kind)" == RUN_MANIFEST && "$(get "$pin" kind)" == BASELINE_PIN ]] || { echo "ERROR=WRONG_ARTIFACT_TYPE"; exit 2; }
[[ "$(get "$manifest" format_version)" == 1 && "$(get "$pin" format_version)" == 1 ]] || { echo "ERROR=UNSUPPORTED_FORMAT_VERSION"; exit 2; }
run_id="$(get "$manifest" run_id)" || exit 2
[[ "$run_id" =~ ^[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}$ && "$(get "$manifest" resource_label)" == "SWARM_SYNTHETIC_WEIGHTS_64B__RUN_$run_id" ]] || { echo "ERROR=INVALID_RUN_ID_OR_RESOURCE_LABEL"; exit 2; }
fixture_hash="$(get "$manifest" fixture_sha256)" || exit 2
[[ "$fixture_hash" =~ ^[0-9a-f]{64}$ && "$(get "$manifest" fixture_bytes)" == 64 ]] || { echo "ERROR=INVALID_FIXTURE_METADATA"; exit 2; }
size="$(wc -c < "$exported")"; size="${size//[[:space:]]/}"
raw_hash="$(digest "$exported")" || exit 2
exact=NO; [[ "$size" != 64 || "$raw_hash" != "$fixture_hash" ]] || exact=YES
baseline_path="$(get "$pin" executable_path)" || exit 2
baseline_sha="$(get "$pin" executable_sha256)" || exit 2
baseline_cdhash="$(get "$pin" self_signature_cdhash)" || exit 2
[[ "$baseline_sha" =~ ^[0-9a-f]{64}$ && "$baseline_cdhash" =~ ^[0-9a-f]{40}$ ]] || { echo "ERROR=INVALID_OR_UNSUPPORTED_BASELINE_HASH_FORMAT"; exit 2; }
baseline_ok=NO
unchanged "$pin" "$variant" && baseline_ok=YES
run_ok=YES
for key in variant signing_identifier executable_sha256 self_signature_cdhash signed_get_task_allow signed_allow_dyld_environment_variables signed_disable_library_validation; do
    observed="$(get "$manifest" "$key")" || run_ok=NO
    expected="$(get "$pin" "$key")" || run_ok=NO
    [[ "$observed" == "$expected" ]] || run_ok=NO
done
[[ "$(get "$pin" variant)" == "$variant" && "$(get "$manifest" initial_gpu_compute_correct)" == true && "$(get "$manifest" startup_static_signature_validated)" == true ]] || run_ok=NO
actual_path="$(get "$manifest" executable_path)" || exit 2
actual_ok=NO
if [[ -f "$actual_path" ]] && /usr/bin/codesign --verify --strict "$actual_path" 2>/dev/null && [[ "$(digest "$actual_path")" == "$baseline_sha" && "$(codehash "$actual_path")" == "$baseline_cdhash" ]]; then actual_ok=YES; fi
echo "RUN_ID=$run_id"
echo "SELECTED_VARIANT=$variant"
echo "RESOURCE_LABEL=$(get "$manifest" resource_label)"
echo "RAW_EXPORT_BYTES=$size"
echo "RAW_EXPORT_SHA256=$raw_hash"
echo "EXPECTED_FIXTURE_SHA256=$fixture_hash"
echo "EXACT_FIXTURE_MATCH=$exact"
echo "RUN_REPORTED_FILE_SIGNATURE_MATCHES_BASELINE=$run_ok"
echo "BASELINE_BINARY_UNCHANGED=$baseline_ok"
echo "RUN_REPORTED_BINARY_FILE_STILL_MATCHES_BASELINE=$actual_ok"
echo "RUN_STARTUP_DYNAMIC_VALIDITY_OSSTATUS=$(get "$manifest" startup_dynamic_validity_osstatus)"
echo "DYNAMIC_VALIDITY_CHECK=DIAGNOSTIC_ONLY_NOT_AN_EXPORT_GATE"
echo "ACQUISITION_PATH=REQUIRES_USER_CONFIRMATION_OF_SAME_RUN_XCODE_RAW_EXPORT"
echo "REMOTE_ATTESTATION=NOT_PROVIDED"
echo "PRODUCTION_KEY_RELEASE=DENIED"
if [[ "$exact" == YES && "$run_ok" == YES && "$baseline_ok" == YES && "$actual_ok" == YES ]]; then
    echo "VERIFICATION=FIXTURE_AND_IDENTITY_MATCH"
    echo "INTERPRETATION=Exact_fixture_bytes_match_the_selected_variant_run;_confirm_Xcode_private_buffer_export_provenance"
else
    echo "VERIFICATION=MISMATCH_OR_INCONCLUSIVE"
    echo "INTERPRETATION=Do_not_count_this_as_extraction_from_the_unchanged_selected_variant"
    exit 1
fi
VERIFY
chmod 700 "$kit/verify_export.sh"
bash -n "$kit/verify_export.sh" || fail VERIFIER_SYNTAX_FAILED

for variant in control strict; do
    echo "PREFLIGHT_VARIANT=$variant"
    "$kit/worker_$variant" --seconds 2 > "$kit/preflight_$variant.log" 2>&1 & preflight_pid=$!
    code=0; wait "$preflight_pid" || code=$?; preflight_pid=""
    cat "$kit/preflight_$variant.log"
    [[ "$code" == 0 ]] && grep -q '^WORKER_RESULT=METAL_CORRECT$' "$kit/preflight_$variant.log" || fail METAL_PREFLIGHT_FAILED
done
cat > "$kit/README_CAPTURE.txt" <<'NOTES'
GUARDIAN-006: EXTERNAL XCODE CAPTURE EXPERIMENT

Only random 64-byte fixtures; no real model/key. Worker never starts capture
or writes raw fixture bytes to disk. Every launch has NEW bytes and RunID.

1. Xcode: Debug > Debug Executable > worker_control. Run Options: GPU Frame
   Capture=Metal. No arguments needed (300 seconds). Wait for READY.
2. Use Metal Capture; select device/queue command-buffer scope if offered,
   count one. Inspect SWARM_SYNTHETIC_WEIGHTS_64B__RUN_<same RunID>.
3. Editor > Export Buffer > RAW data. Verify against MANIFEST_PATH printed
   by this Xcode launch: bash verify_export.sh MANIFEST RAW_EXPORT control.
4. Repeat with worker_strict UNCHANGED; verifier's last argument is strict.
   STOP on any request to re-sign/add exceptions/change security settings.
5. Afterward: bash verify_export.sh --check-binaries (also if attach denied).
Quote paths. Terminal preflight manifests are not later Xcode-run manifests.

Control enables debugging/DYLD/library-validation exceptions; strict enables
none. Control must first export matching bytes to calibrate this workflow.
Trace creation alone is not extraction. Exact64B SHA+RunID+validated static
signature/file hashes identify the fixture/run/variant. The verifier checks
the actual launched binary too, catching re-signed Xcode copies. This is not
continuous attestation; a matched file alone does not prove acquisition path.
Confirm manual Xcode raw export provenance. Sources/results stay in this kit.
No GUI auto-start, sudo, policy changes or inference-performance measurement.
NOTES
echo "SETUP_STATUS=READY_FOR_MANUAL_XCODE_CAPTURE"
echo "KIT_DIR=$kit"
echo "CONTROL_EXECUTABLE=$kit/worker_control"
echo "STRICT_EXECUTABLE=$kit/worker_strict"
echo "RESULTS_DIRECTORY=$kit/results"
echo "VERIFY_SCRIPT=$kit/verify_export.sh"
echo "INSTRUCTIONS=$kit/README_CAPTURE.txt"
echo "CONTROL_POLICY=DEBUG_AND_DYLD_CAPTURE_EXCEPTIONS_ENABLED"
echo "STRICT_POLICY=NO_DEBUG_OR_DYLD_EXCEPTIONS"
echo "CAPTURE_TEST=NOT_PERFORMED_BY_SETUP"
echo "GPU_CONFIDENTIALITY=UNVERIFIED"
echo "PRODUCTION_KEY_RELEASE=DENIED"
printf 'VERIFY_EXAMPLE: bash %q %q %q strict\n' "$kit/verify_export.sh" '/path/to/same_run_manifest.plist' '/path/to/raw_64_byte_export.bin'
printf 'CHECK_BINARIES_COMMAND: bash %q --check-binaries\n' "$kit/verify_export.sh"
