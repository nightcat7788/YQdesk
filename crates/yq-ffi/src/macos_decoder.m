// One H.264 receiver owns one decoder. Rust calls decode serially on its
// decode thread. No Flutter or AppKit thread waits for VideoToolbox.
#import <Foundation/Foundation.h>
#import <VideoToolbox/VideoToolbox.h>
#import <CoreVideo/CVPixelBufferIOSurface.h>

// Each submission has its own result. A timed-out caller never reads this
// object again. Any late pixel dies with the work block that produced it.
@interface YQMacDecodeResult : NSObject {
@public
    OSStatus status;
    CVPixelBufferRef pixel;
}
@end

@implementation YQMacDecodeResult
- (void)dealloc {
    if (pixel) CVPixelBufferRelease(pixel);
}
@end

@interface YQMacDecoder : NSObject {
    VTDecompressionSessionRef _session;
    CMVideoFormatDescriptionRef _format;
    NSData *_sps, *_pps;
    uint32_t _width, _height;
@public
    dispatch_queue_t queue;
    dispatch_semaphore_t slot;
}
- (void)reset;
- (OSStatus)prepare:(NSData *)sps pps:(NSData *)pps width:(uint32_t)width height:(uint32_t)height;
- (OSStatus)decode:(CMBlockBufferRef)data sequence:(uint64_t)seq result:(YQMacDecodeResult *)result;
@end

@implementation YQMacDecoder
- (instancetype)init {
    if ((self = [super init])) {
        queue = dispatch_queue_create("yqdesk.mac.decode", DISPATCH_QUEUE_SERIAL);
        slot = dispatch_semaphore_create(1);
    }
    return self;
}

- (void)reset {
    if (_session) {
        VTDecompressionSessionInvalidate(_session);
        CFRelease(_session);
        _session = NULL;
    }
    if (_format) {
        CFRelease(_format);
        _format = NULL;
    }
    _sps = _pps = nil;
}

- (void)dealloc {
    [self reset];
}

- (OSStatus)prepare:(NSData *)sps pps:(NSData *)pps width:(uint32_t)width height:(uint32_t)height {
    if (_session && _width == width && _height == height &&
        [_sps isEqualToData:sps] && [_pps isEqualToData:pps]) return noErr;

    [self reset];
    const uint8_t *sets[] = {sps.bytes, pps.bytes};
    const size_t lengths[] = {sps.length, pps.length};
    OSStatus status = CMVideoFormatDescriptionCreateFromH264ParameterSets(
        NULL, 2, sets, lengths, 4, &_format);
    if (status) return status;
    // H.264 can pad a 1080-line desktop to 1088 coded lines. The remote
    // coordinate system uses the clean aperture in pixels, ignoring SAR.
    CMVideoDimensions coded = CMVideoFormatDescriptionGetDimensions(_format);
    CGSize visible = CMVideoFormatDescriptionGetPresentationDimensions(_format, false, true);
    if (visible.width != width || visible.height != height ||
        coded.width < visible.width || coded.height < visible.height)
        return kVTVideoDecoderBadDataErr;

    NSDictionary *spec = @{
        (__bridge NSString *)kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder: @YES
    };
    NSDictionary *attributes = @{
        (__bridge NSString *)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_32BGRA),
        (__bridge NSString *)kCVPixelBufferWidthKey: @(width),
        (__bridge NSString *)kCVPixelBufferHeightKey: @(height),
        (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey: @{},
        (__bridge NSString *)kCVPixelBufferMetalCompatibilityKey: @YES
    };
    status = VTDecompressionSessionCreate(NULL, _format, (__bridge CFDictionaryRef)spec,
        (__bridge CFDictionaryRef)attributes, NULL, &_session);
    if (status) return status;
    if (coded.width != visible.width || coded.height != visible.height) {
        // Normal scaling would squeeze padding into the desktop. Crop
        // exactly to the validated visible size or reject the frame.
        NSDictionary *transfer = @{
            (__bridge NSString *)kVTPixelTransferPropertyKey_ScalingMode:
                (__bridge NSString *)kVTScalingMode_CropSourceToCleanAperture
        };
        status = VTSessionSetProperty(_session, kVTDecompressionPropertyKey_PixelTransferProperties,
                                      (__bridge CFDictionaryRef)transfer);
        if (status) return status;
    }
    VTSessionSetProperty(_session, kVTDecompressionPropertyKey_RealTime, kCFBooleanTrue);
    _width = width;
    _height = height;
    _sps = sps;
    _pps = pps;
    return noErr;
}

- (OSStatus)decode:(CMBlockBufferRef)data sequence:(uint64_t)seq result:(YQMacDecodeResult *)result {
    size_t length = CMBlockBufferGetDataLength(data);
    CMSampleTimingInfo timing = {kCMTimeInvalid, CMTimeMake((int64_t)seq, 60), kCMTimeInvalid};
    CMSampleBufferRef sample = NULL;
    OSStatus status = CMSampleBufferCreateReady(NULL, data, _format, 1, 1, &timing, 1,
                                              &length, &sample);
    if (status) return status;
    // Clear both async and temporal-processing flags. A single IDR must
    // produce its own output without waiting for a second input sample.
    result->status = kVTVideoDecoderBadDataErr;
    status = VTDecompressionSessionDecodeFrameWithOutputHandler(_session, sample, 0, NULL,
        ^(OSStatus error, VTDecodeInfoFlags flags, CVImageBufferRef image, CMTime pts, CMTime duration) {
            if (error) {
                result->status = error;
                return;
            }
            if (!image || (flags & kVTDecodeInfo_FrameDropped) ||
                CVPixelBufferGetPixelFormatType(image) != kCVPixelFormatType_32BGRA ||
                CVPixelBufferGetWidth(image) != self->_width ||
                CVPixelBufferGetHeight(image) != self->_height ||
                !CVPixelBufferGetIOSurface(image)) return;
            result->pixel = CVPixelBufferRetain(image);
            result->status = noErr;
        });
    CFRelease(sample);
    return status ? status : result->status;
}
@end

void *yq_mac_decoder_create(void) {
    return (__bridge_retained void *)[YQMacDecoder new];
}

void yq_mac_decoder_destroy(void *decoder) {
    @autoreleasepool {
        (void)(__bridge_transfer YQMacDecoder *)decoder;
    }
}

int32_t yq_mac_decoder_decode(void *decoder, const uint8_t *sps, size_t sps_len,
                              const uint8_t *pps, size_t pps_len,
                              const uint8_t *avcc, size_t avcc_len,
                              uint32_t width, uint32_t height, uint64_t seq, void **out_pixel) {
    if (!out_pixel) return kVTParameterErr;
    *out_pixel = NULL;
    if (!decoder || !sps || !pps || !avcc || !width || !height ||
        sps_len < 2 || sps_len > UINT16_MAX || pps_len < 2 || pps_len > UINT16_MAX ||
        (sps[0] & 0x9f) != 7 || (pps[0] & 0x9f) != 8 ||
        avcc_len < 5 || avcc_len > 16 * 1024 * 1024) return kVTParameterErr;

    @autoreleasepool {
        YQMacDecoder *owner = (__bridge YQMacDecoder *)decoder;
        // Never build up waiting jobs behind a timed-out driver call.
        if (dispatch_semaphore_wait(owner->slot, DISPATCH_TIME_NOW))
            return kVTVideoDecoderNotAvailableNowErr;
        // The queue may outlive this FFI call. Own every byte it uses.
        NSData *sequence = [NSData dataWithBytes:sps length:sps_len];
        NSData *picture = [NSData dataWithBytes:pps length:pps_len];
        CMBlockBufferRef data = NULL;
        OSStatus error = CMBlockBufferCreateWithMemoryBlock(NULL, NULL, avcc_len,
            kCFAllocatorDefault, NULL, 0, avcc_len, 0, &data);
        if (!error) error = CMBlockBufferReplaceDataBytes(avcc, data, 0, avcc_len);
        if (error) {
            if (data) CFRelease(data);
            dispatch_semaphore_signal(owner->slot);
            return error;
        }

        YQMacDecodeResult *result = [YQMacDecodeResult new];
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        dispatch_async(owner->queue, ^{
            @autoreleasepool {
                OSStatus status = [owner prepare:sequence pps:picture width:width height:height];
                if (!status) status = [owner decode:data sequence:seq result:result];
                CFRelease(data);
                if (status) [owner reset];
                result->status = status;
                dispatch_semaphore_signal(owner->slot);
                dispatch_semaphore_signal(done);
            }
        });
        if (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 500 * NSEC_PER_MSEC))) {
            // The serial queue invalidates this session before the next
            // submission. Do not synchronously wait for a wedged driver.
            dispatch_async(owner->queue, ^{ [owner reset]; });
            return kVTVideoDecoderNotAvailableNowErr;
        }
        if (result->status) return result->status;
        if (!result->pixel) return kVTVideoDecoderBadDataErr;
        *out_pixel = CVPixelBufferRetain(result->pixel);
        return noErr;
    }
}

void yq_mac_pixel_retain(void *pixel) {
    if (pixel) CVPixelBufferRetain((CVPixelBufferRef)pixel);
}

void yq_mac_pixel_release(void *pixel) {
    if (pixel) CVPixelBufferRelease((CVPixelBufferRef)pixel);
}
