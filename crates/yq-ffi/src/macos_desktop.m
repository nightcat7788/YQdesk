// Narrow C bridge. Nothing in this file requests TCC access.
// All methods are called from Rust worker threads, never the AppKit thread.
#import <ApplicationServices/ApplicationServices.h>
#import <Foundation/Foundation.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <VideoToolbox/VideoToolbox.h>

bool yqm_supported(void) {
    if (@available(macOS 12.3, *)) return true;
    return false;
}

bool yqm_screen(void) { return yqm_supported() && CGPreflightScreenCaptureAccess(); }
bool yqm_input(void) {
    @autoreleasepool {
        return [[NSBundle.mainBundle objectForInfoDictionaryKey:@"YQDesktopControl"] boolValue]
            && !getenv("APP_SANDBOX_CONTAINER_ID")
            && AXIsProcessTrusted() && CGPreflightPostEventAccess();
    }
}

uint32_t yqm_display(uint32_t *width, uint32_t *height) {
    CGDirectDisplayID display = CGMainDisplayID();
    *width = (uint32_t)CGDisplayPixelsWide(display);
    *height = (uint32_t)CGDisplayPixelsHigh(display);
    return display;
}

static double yqm_now(void) {
    return CMTimeGetSeconds(CMClockGetTime(CMClockGetHostTimeClock()));
}

API_AVAILABLE(macos(12.3))
@interface YQMacScreen : NSObject <SCStreamOutput, SCStreamDelegate> {
    NSCondition *_condition;
    CVPixelBufferRef _latest;
    BOOL _failed;
    BOOL _updated;
    double _lastDelivery;
}
@property (nonatomic, strong) SCStream *stream;
@property (nonatomic) CGDirectDisplayID display;
- (void)fail;
- (CVPixelBufferRef)next:(int)timeout status:(int *)status CF_RETURNS_RETAINED;
@end

@implementation YQMacScreen
- (instancetype)init {
    if ((self = [super init])) _condition = [NSCondition new];
    return self;
}
- (void)dealloc {
    if (_latest) CVPixelBufferRelease(_latest);
}
- (void)fail {
    [_condition lock];
    _failed = YES;
    if (_latest) {
        CVPixelBufferRelease(_latest);
        _latest = NULL;
    }
    [_condition broadcast];
    [_condition unlock];
}
- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error { [self fail]; }
- (void)stream:(SCStream *)stream didOutputSampleBuffer:(CMSampleBufferRef)sample
        ofType:(SCStreamOutputType)type {
    if (type != SCStreamOutputTypeScreen || !CMSampleBufferIsValid(sample)) return;
    NSArray *attachments = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, false);
    NSNumber *state = attachments.firstObject[SCStreamFrameInfoStatus];
    if (!state) return;
    if (state.integerValue == SCFrameStatusStopped || state.integerValue == SCFrameStatusBlank ||
        state.integerValue == SCFrameStatusSuspended) {
        [self fail];
        return;
    }
    if (state.integerValue != SCFrameStatusComplete) return;
    CVImageBufferRef image = CMSampleBufferGetImageBuffer(sample);
    if (!image) return;
    [_condition lock];
    if (_failed) {
        [_condition unlock];
        return;
    }
    if (_latest) CVPixelBufferRelease(_latest);
    _latest = CVPixelBufferRetain(image);
    _updated = YES;
    [_condition signal];
    [_condition unlock];
}
- (CVPixelBufferRef)next:(int)timeout status:(int *)status {
    [_condition lock];
    if (!_failed && !_updated)
        [_condition waitUntilDate:[NSDate dateWithTimeIntervalSinceNow:timeout / 1000.0]];
    CVPixelBufferRef image = NULL;
    double now = yqm_now();
    if (_failed || self.display != CGMainDisplayID()) {
        *status = -1;
    } else if (_latest && (_updated || now - _lastDelivery >= 0.5)) {
        // Retain just the newest IOSurface. A still screen must also recover
        // from a lost keyframe without waiting for someone to move the mouse.
        image = CVPixelBufferRetain(_latest);
        _updated = NO;
        _lastDelivery = now;
    }
    [_condition unlock];
    return image;
}
@end

void *yqm_start(uint32_t displayID, uint16_t width, uint16_t height,
                const void *context, uint64_t generation,
                bool (*active)(const void *, uint64_t)) {
    @autoreleasepool {
        if (!yqm_screen() || !displayID || displayID != CGMainDisplayID()) return NULL;
        if (@available(macOS 12.3, *)) {
            dispatch_semaphore_t ready = dispatch_semaphore_create(0);
            __block SCDisplay *display = nil;
            [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                onScreenWindowsOnly:YES completionHandler:^(SCShareableContent *content, NSError *error) {
                    for (SCDisplay *candidate in content.displays) {
                        if (candidate.displayID == displayID) { display = candidate; break; }
                    }
                    dispatch_semaphore_signal(ready);
                }];
            // No callback into Rust from the asynchronous block: the context
            // is valid only while this worker waits. Stop promptly on pause.
            const double deadline = yqm_now() + 4.0;
            for (;;) {
                const double remaining = deadline - yqm_now();
                if (remaining <= 0 || !active(context, generation)) return NULL;
                const int64_t wait = (int64_t)(MIN(remaining, 0.025) * NSEC_PER_SEC);
                if (!dispatch_semaphore_wait(ready, dispatch_time(DISPATCH_TIME_NOW, wait))) break;
            }
            if (!active(context, generation) || !display || !yqm_screen()) return NULL;

            SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:display excludingWindows:@[]];
            SCStreamConfiguration *cfg = [SCStreamConfiguration new];
            cfg.width = width;
            cfg.height = height;
            cfg.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
            cfg.showsCursor = YES;
            cfg.minimumFrameInterval = CMTimeMake(1, 30);
            cfg.queueDepth = 3;
            YQMacScreen *sink = [YQMacScreen new];
            sink.display = displayID;
            sink.stream = [[SCStream alloc] initWithFilter:filter configuration:cfg delegate:sink];
            dispatch_queue_t queue = dispatch_queue_create("yqdesk.screencapture", DISPATCH_QUEUE_SERIAL);
            if (![sink.stream addStreamOutput:sink type:SCStreamOutputTypeScreen
                                    sampleHandlerQueue:queue error:NULL]) return NULL;
            // Keep async startup cancellable. The first frame is also the
            // input authorization barrier on the Rust side.
            [sink.stream startCaptureWithCompletionHandler:^(NSError *error) {
                if (error) [sink fail];
            }];
            return (__bridge_retained void *)sink;
        }
        return NULL;
    }
}

void *yqm_next(void *ptr, int timeout, int *status) {
    @autoreleasepool {
        if (@available(macOS 12.3, *))
            return [(__bridge YQMacScreen *)ptr next:timeout status:status];
        *status = -1;
        return NULL;
    }
}

void yqm_stop(void *ptr) {
    @autoreleasepool {
        if (@available(macOS 12.3, *)) {
            YQMacScreen *sink = (__bridge_transfer YQMacScreen *)ptr;
            [sink fail];
            SCStream *stream = sink.stream;
            sink.stream = nil;
            [stream stopCaptureWithCompletionHandler:^(NSError *error) {
                [stream removeStreamOutput:sink type:SCStreamOutputTypeScreen error:NULL];
            }];
        }
    }
}

void yqm_release(void *ptr) { CFRelease(ptr); }

bool yqm_bitrate(VTCompressionSessionRef session, uint32_t kbps) {
    @autoreleasepool {
        return VTSessionSetProperty(session, kVTCompressionPropertyKey_AverageBitRate,
                                    (__bridge CFNumberRef)@(kbps * 1000LL)) == noErr;
    }
}

void yqm_destroy_encoder(VTCompressionSessionRef session) {
    VTCompressionSessionInvalidate(session);
    CFRelease(session);
}

VTCompressionSessionRef yqm_encoder(uint16_t width, uint16_t height, uint32_t kbps) {
    @autoreleasepool {
        VTCompressionSessionRef session = NULL;
        if (VTCompressionSessionCreate(NULL, width, height, kCMVideoCodecType_H264,
                NULL, NULL, NULL, NULL, NULL, &session) != noErr) return NULL;
        if (VTSessionSetProperty(session, kVTCompressionPropertyKey_RealTime, kCFBooleanTrue) ||
            VTSessionSetProperty(session, kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse) ||
            VTSessionSetProperty(session, kVTCompressionPropertyKey_ProfileLevel,
                                 kVTProfileLevel_H264_Baseline_AutoLevel) ||
            !yqm_bitrate(session, kbps) || VTCompressionSessionPrepareToEncodeFrames(session)) {
            yqm_destroy_encoder(session);
            return NULL;
        }
        return session;
    }
}

// Borrowed byte ranges remain valid as long as the returned sample is held.
typedef struct {
    const uint8_t *data, *sps, *pps;
    size_t size, sps_size, pps_size;
    int length_size;
} YQMacPacket;

void *yqm_encode(VTCompressionSessionRef session, CVPixelBufferRef pixel, int64_t timestamp,
                 bool keyframe, YQMacPacket *out) {
    @autoreleasepool {
        NSDictionary *properties = keyframe ?
            @{(__bridge NSString *)kVTEncodeFrameOptionKey_ForceKeyFrame: @YES} : nil;
        __block id result = nil;
        OSStatus rc = VTCompressionSessionEncodeFrameWithOutputHandler(session, pixel,
            CMTimeMake(timestamp, 1000000000), kCMTimeInvalid, (__bridge CFDictionaryRef)properties,
            NULL, ^(OSStatus status, VTEncodeInfoFlags flags, CMSampleBufferRef sample) {
                if (!status && !(flags & kVTEncodeInfo_FrameDropped) && sample)
                    result = (__bridge id)sample;
            });
        if (rc || VTCompressionSessionCompleteFrames(session, kCMTimeInvalid) || !result) return NULL;
        CMSampleBufferRef sample = (__bridge CMSampleBufferRef)result;
        CMBlockBufferRef data = CMSampleBufferGetDataBuffer(sample);
        size_t contiguous = 0;
        char *bytes = NULL;
        if (!data || CMBlockBufferGetDataPointer(data, 0, &contiguous, &out->size, &bytes)) return NULL;
        out->data = contiguous == out->size ? (const uint8_t *)bytes : NULL;
        CMVideoFormatDescriptionRef format = CMSampleBufferGetFormatDescription(sample);
        if (!format || CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format, 0, &out->sps,
                          &out->sps_size, NULL, &out->length_size)) return NULL;
        NSArray *attachments = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, false);
        NSNumber *delta = attachments.firstObject[(__bridge NSString *)kCMSampleAttachmentKey_NotSync];
        if (delta.boolValue) {
            out->sps_size = 0;
        } else if (CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format, 1, &out->pps,
                                         &out->pps_size, NULL, NULL)) return NULL;
        return (__bridge_retained void *)result;
    }
}

bool yqm_copy_data(CMSampleBufferRef sample, uint8_t *dst, size_t len) {
    CMBlockBufferRef data = CMSampleBufferGetDataBuffer(sample);
    return data && CMBlockBufferGetDataLength(data) == len &&
        CMBlockBufferCopyDataBytes(data, 0, len, dst) == noErr;
}

static void yqm_send(CGEventRef event, uint64_t modifiers) {
    if (!event) return;
    CGEventSetFlags(event, modifiers);
    CGEventPost(kCGHIDEventTap, event);
    CFRelease(event);
}

void yqm_key(uint16_t code, bool down, uint64_t modifiers) {
    yqm_send(CGEventCreateKeyboardEvent(NULL, code, down), modifiers);
}

void yqm_text(const uint16_t *text, size_t len) {
    for (int i = 0; i < 2; ++i) {
        CGEventRef event = CGEventCreateKeyboardEvent(NULL, 0, i == 0);
        if (!event) return;
        CGEventKeyboardSetUnicodeString(event, len, text);
        yqm_send(event, 0);
    }
}

// action = 0 move, 1 down, 2 up, 3 wheel. Coordinates are normalized to
// the main display, in Quartz points (distinct from Retina backing pixels).
void yqm_mouse(int action, int button, uint16_t x, uint16_t y, int dx, int dy, uint64_t modifiers) {
    CGRect bounds = CGDisplayBounds(CGMainDisplayID());
    CGPoint point = CGPointMake(bounds.origin.x + x / 65535.0 * MAX(0, bounds.size.width - 1),
                                bounds.origin.y + y / 65535.0 * MAX(0, bounds.size.height - 1));
    if (action == 3) {
        CGEventRef event = CGEventCreateScrollWheelEvent(NULL, kCGScrollEventUnitLine, 2, dy, dx);
        if (event) CGEventSetLocation(event, point);
        yqm_send(event, modifiers);
        return;
    }
    static const CGEventType types[3][3] = {
        { kCGEventLeftMouseDragged, kCGEventRightMouseDragged, kCGEventOtherMouseDragged },
        { kCGEventLeftMouseDown, kCGEventRightMouseDown, kCGEventOtherMouseDown },
        { kCGEventLeftMouseUp, kCGEventRightMouseUp, kCGEventOtherMouseUp }
    };
    if (action < 0 || action > 2 || button < -1 || button > 4) return;
    CGEventType type = button < 0 ? kCGEventMouseMoved : types[action][MIN(2, button)];
    yqm_send(CGEventCreateMouseEvent(NULL, type, point, MAX(0, button)), modifiers);
}
