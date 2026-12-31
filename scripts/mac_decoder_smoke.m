// Run on a Mac from the workspace root. This test never captures a screen.
// xcrun --sdk macosx clang -fobjc-arc -fblocks -mmacosx-version-min=12.0 scripts/mac_decoder_smoke.m -framework Foundation -framework VideoToolbox -framework CoreMedia -framework CoreVideo -framework CoreFoundation -o /tmp/yq-mac-decoder-smoke
// /tmp/yq-mac-decoder-smoke
// Compile in one translation unit to stall the private decode queue without
// adding test-only entry points to the shipping library.
#import "../crates/yq-ffi/src/macos_decoder.m"
#include <assert.h>
#include <stdio.h>

// Synthetic baseline H.264 solid-color IDRs. Each sample contains one
// big-endian length-prefixed NAL. All use the same PPS.
static const uint8_t pps[] = {0x68, 0xce, 0x0f, 0xc8};
static const uint8_t redSPS[] = {
    0x67, 0x42, 0xc0, 0x0a, 0xda, 0x10, 0x9b, 0x01, 0x10, 0x00, 0x00,
    0x03, 0x00, 0x10, 0x00, 0x00, 0x03, 0x03, 0xc8, 0xf1, 0x22, 0x6a
};
// Same macroblocks as red, with a two-line bottom crop in the SPS.
static const uint8_t croppedSPS[] = {
    0x67, 0x42, 0xc0, 0x0a, 0xda, 0x10, 0x9f, 0xac, 0x04, 0x40, 0x00,
    0x00, 0x03, 0x00, 0x40, 0x00, 0x00, 0x0f, 0x23, 0xc4, 0x89, 0xa8
};
static const uint8_t red[] = {
    0x00, 0x00, 0x00, 0x1f, 0x65, 0x88, 0x84, 0x3a, 0x11, 0x8a, 0x00, 0x02,
    0x18, 0xf1, 0xc0, 0x00, 0x40, 0xf6, 0x38, 0x00, 0x08, 0x79, 0x49, 0xc9,
    0xc9, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xe0
};
static const uint8_t blueSPS[] = {
    0x67, 0x42, 0xc0, 0x0a, 0xda, 0x08, 0x26, 0xc0, 0x44, 0x00, 0x00, 0x03,
    0x00, 0x04, 0x00, 0x00, 0x03, 0x00, 0xf2, 0x3c, 0x48, 0x9a, 0x80
};
static const uint8_t blue[] = {
    0x00, 0x00, 0x00, 0x2c, 0x65, 0x88, 0x84, 0x3a, 0x11, 0x8a, 0x00, 0x02,
    0x31, 0x71, 0xc0, 0x00, 0x43, 0xca, 0x38, 0x00, 0x08, 0x05, 0xc9, 0xc9,
    0xc9, 0xc9, 0xc9, 0xc9, 0xc9, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7,
    0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xd7, 0x5d, 0x75, 0xe0
};

static void checkPixel(CVPixelBufferRef image, size_t width, size_t height, size_t channel) {
    assert(image && CVPixelBufferGetWidth(image) == width && CVPixelBufferGetHeight(image) == height);
    assert(CVPixelBufferGetPixelFormatType(image) == kCVPixelFormatType_32BGRA);
    assert(CVPixelBufferGetIOSurface(image));
    assert(CVPixelBufferLockBaseAddress(image, kCVPixelBufferLock_ReadOnly) == kCVReturnSuccess);
    const uint8_t *bgra = CVPixelBufferGetBaseAddress(image);
    assert(bgra && bgra[channel] > 200 && bgra[2 - channel] < 50);
    CVPixelBufferUnlockBaseAddress(image, kCVPixelBufferLock_ReadOnly);
}

#define DECODE(color, width, seq, out) \
    yq_mac_decoder_decode(decoder, color##SPS, sizeof(color##SPS), pps, sizeof(pps), \
                          color, sizeof(color), width, 64, seq, out)

int main(void) {
    @autoreleasepool {
        void *decoder = yq_mac_decoder_create();
        assert(decoder);
        void *first = NULL, *next = NULL;
        assert(DECODE(red, 64, 0, &first) == 0);
        checkPixel(first, 64, 64, 2); // No second packet needed.
        yq_mac_pixel_retain(first);
        yq_mac_pixel_release(first);
        assert(DECODE(red, 64, 1, &next) == 0);
        checkPixel(next, 64, 64, 2);
        yq_mac_pixel_release(next);
        assert(DECODE(blue, 128, 2, &next) == 0);
        checkPixel(next, 128, 64, 0);
        yq_mac_pixel_release(next);
        next = first;
        assert(DECODE(blue, 64, 3, &next) != 0 && next == NULL);

        dispatch_queue_t queue = ((__bridge YQMacDecoder *)decoder)->queue;
        dispatch_semaphore_t gate = dispatch_semaphore_create(0);
        dispatch_async(queue, ^{ dispatch_semaphore_wait(gate, DISPATCH_TIME_FOREVER); });
        assert(DECODE(blue, 128, 4, &next) == kVTVideoDecoderNotAvailableNowErr && !next);
        assert(DECODE(red, 64, 5, &next) == kVTVideoDecoderNotAvailableNowErr && !next);
        dispatch_semaphore_signal(gate);
        dispatch_sync(queue, ^{}); // Drain late output and the queued session reset.
        assert(DECODE(red, 64, 6, &next) == 0);
        checkPixel(next, 64, 64, 2);
        yq_mac_pixel_release(next);
        assert(yq_mac_decoder_decode(decoder, croppedSPS, sizeof(croppedSPS), pps, sizeof(pps),
            red, sizeof(red), 64, 64, 7, &next) != 0 && next == NULL);
        assert(yq_mac_decoder_decode(decoder, croppedSPS, sizeof(croppedSPS), pps, sizeof(pps),
            red, sizeof(red), 64, 62, 8, &next) == 0);
        yq_mac_decoder_destroy(decoder);
        checkPixel(first, 64, 64, 2); // A Flutter-owned reference outlives its session.
        checkPixel(next, 64, 62, 2);
        yq_mac_pixel_release(next);
        yq_mac_pixel_release(first);
        puts("macOS single-frame decode, crop, resize, timeout and retained pixel checks passed");
    }
    return 0;
}
