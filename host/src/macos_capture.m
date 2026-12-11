#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <CoreGraphics/CoreGraphics.h>
#import <AppKit/NSEvent.h>
#import <Foundation/Foundation.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <VideoToolbox/VideoToolbox.h>
#import <dispatch/dispatch.h>
#import <math.h>
#import <stdbool.h>
#import <stdint.h>
#import <stdatomic.h>
#import <stdio.h>
#import <stdlib.h>
#import <string.h>

typedef void (*SSEncodedFrameCallback)(
    void *context,
    uint64_t capture_time_ns,
    int32_t encode_status,
    const uint8_t *data,
    size_t data_length,
    uint8_t nal_length_size,
    bool is_keyframe,
    const uint8_t *sps,
    size_t sps_length,
    const uint8_t *pps,
    size_t pps_length);
typedef uint64_t (*SSHostClockCallback)(void *context);

@interface SSCaptureOutput : NSObject <SCStreamOutput, SCStreamDelegate> {
@public
    atomic_bool forceKeyFrame;
}
@property(nonatomic, assign) VTCompressionSessionRef encoder;
@property(nonatomic, assign) void *context;
@property(nonatomic, assign) SSEncodedFrameCallback callback;
@property(nonatomic, assign) SSHostClockCallback clockCallback;
@property(nonatomic, assign) uint8_t nalLengthSize;
@end

@interface SSCaptureHandle : NSObject
@property(nonatomic, strong) SCStream *stream;
@property(nonatomic, strong) SSCaptureOutput *output;
@property(nonatomic, assign) VTCompressionSessionRef encoder;
@property(nonatomic, strong) dispatch_queue_t sampleQueue;
@end

@implementation SSCaptureHandle
@end

static void ss_set_error(char *output, size_t capacity, NSString *message) {
    if (output == NULL || capacity == 0) return;
    const char *text = message.UTF8String ?: "unknown macOS capture error";
    strlcpy(output, text, capacity);
}

static OSStatus ss_set_number(VTCompressionSessionRef session, CFStringRef key, int value) {
    CFNumberRef number = CFNumberCreate(kCFAllocatorDefault, kCFNumberIntType, &value);
    if (number == NULL) return paramErr;
    OSStatus status = VTSessionSetProperty(session, key, number);
    CFRelease(number);
    return status;
}

static OSStatus ss_set_average_bitrate_with_peak_cap(VTCompressionSessionRef session, uint32_t bitrate) {
    OSStatus average_status = ss_set_number(session, kVTCompressionPropertyKey_AverageBitRate, (int)bitrate);
    if (average_status != noErr) return average_status;

    // Keep the average target while bounding one-second bursts. Apple documents
    // this property as a hard windowed cap and recommends pairing it with the
    // average-rate target when both are supported.
    int cap_bytes = (int)(((uint64_t)bitrate * 5 + 31) / 32); // 125% of target, converted to bytes.
    int window_seconds = 1;
    CFNumberRef bytes_number = CFNumberCreate(kCFAllocatorDefault, kCFNumberIntType, &cap_bytes);
    CFNumberRef seconds_number = CFNumberCreate(kCFAllocatorDefault, kCFNumberIntType, &window_seconds);
    if (bytes_number == NULL || seconds_number == NULL) {
        if (bytes_number != NULL) CFRelease(bytes_number);
        if (seconds_number != NULL) CFRelease(seconds_number);
        NSLog(@"VideoToolbox data-rate cap allocation failed; keeping average bitrate target");
        return noErr;
    }

    const void *limit_values[] = {bytes_number, seconds_number};
    CFArrayRef limits = CFArrayCreate(kCFAllocatorDefault, limit_values, 2, &kCFTypeArrayCallBacks);
    CFRelease(bytes_number);
    CFRelease(seconds_number);
    if (limits == NULL) {
        NSLog(@"VideoToolbox data-rate cap allocation failed; keeping average bitrate target");
        return noErr;
    }

    OSStatus cap_status = VTSessionSetProperty(session, kVTCompressionPropertyKey_DataRateLimits, limits);
    CFRelease(limits);
    if (cap_status == noErr) {
        NSLog(@"VideoToolbox average bitrate target %u bps with a one-second hard cap at 125%%", bitrate);
    } else {
        NSLog(@"VideoToolbox data-rate cap unavailable (%d); keeping average bitrate target", (int)cap_status);
    }
    return noErr;
}

static void ss_report_encode_error(SSCaptureOutput *output, void *source_frame_refcon, OSStatus status) {
    if (output == nil || output.callback == NULL) return;
    output.callback(
        output.context,
        (uint64_t)(uintptr_t)source_frame_refcon,
        (int32_t)status,
        NULL,
        0,
        output.nalLengthSize,
        false,
        NULL,
        0,
        NULL,
        0);
}

static void ss_report_frame_drop(SSCaptureOutput *output, void *source_frame_refcon) {
    if (output == nil || output.callback == NULL) return;
    output.callback(
        output.context,
        (uint64_t)(uintptr_t)source_frame_refcon,
        noErr,
        NULL,
        0,
        output.nalLengthSize,
        false,
        NULL,
        0,
        NULL,
        0);
}

static void ss_encoded_frame(
    void *output_refcon,
    void *source_frame_refcon,
    OSStatus status,
    VTEncodeInfoFlags info_flags,
    CMSampleBufferRef sample_buffer) {
    SSCaptureOutput *output = (__bridge SSCaptureOutput *)output_refcon;
    if (status != noErr || sample_buffer == NULL || output.callback == NULL) {
        if (status != noErr) NSLog(@"VideoToolbox encode callback failed: %d", (int)status);
        if (status != noErr) ss_report_encode_error(output, source_frame_refcon, status);
        else if (sample_buffer == NULL && (info_flags & kVTEncodeInfo_FrameDropped) != 0) {
            ss_report_frame_drop(output, source_frame_refcon);
        } else if (sample_buffer == NULL) {
            ss_report_encode_error(output, source_frame_refcon, paramErr);
        }
        return;
    }

    CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sample_buffer);
    if (block == NULL) {
        ss_report_encode_error(output, source_frame_refcon, paramErr);
        return;
    }
    size_t contiguous_length = 0;
    size_t total_length = 0;
    char *encoded_bytes = NULL;
    OSStatus data_status = CMBlockBufferGetDataPointer(block, 0, &contiguous_length, &total_length, &encoded_bytes);
    if (data_status != kCMBlockBufferNoErr || total_length == 0) {
        ss_report_encode_error(output, source_frame_refcon, data_status != kCMBlockBufferNoErr ? data_status : paramErr);
        return;
    }

    void *temporary = NULL;
    if (contiguous_length < total_length) {
        temporary = malloc(total_length);
        if (temporary == NULL) {
            ss_report_encode_error(output, source_frame_refcon, paramErr);
            return;
        }
        data_status = CMBlockBufferCopyDataBytes(block, 0, total_length, temporary);
        if (data_status != kCMBlockBufferNoErr) {
            free(temporary);
            ss_report_encode_error(output, source_frame_refcon, data_status);
            return;
        }
        encoded_bytes = temporary;
    }

    bool is_keyframe = true;
    CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sample_buffer, false);
    if (attachments != NULL && CFArrayGetCount(attachments) > 0) {
        CFDictionaryRef first = (CFDictionaryRef)CFArrayGetValueAtIndex(attachments, 0);
        if (first != NULL) {
            CFTypeRef not_sync = CFDictionaryGetValue(first, kCMSampleAttachmentKey_NotSync);
            if (not_sync != NULL && CFGetTypeID(not_sync) == CFBooleanGetTypeID()) {
                is_keyframe = !CFBooleanGetValue((CFBooleanRef)not_sync);
            }
        }
    }

    const uint8_t *sps = NULL;
    const uint8_t *pps = NULL;
    size_t sps_length = 0;
    size_t pps_length = 0;
    int nal_length_size = output.nalLengthSize > 0 ? output.nalLengthSize : 4;
    if (is_keyframe) {
        CMFormatDescriptionRef format = CMSampleBufferGetFormatDescription(sample_buffer);
        size_t parameter_set_count = 0;
        int header_length = 0;
        OSStatus sps_status = format == NULL ? paramErr : CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
            format, 0, &sps, &sps_length, &parameter_set_count, &header_length);
        OSStatus pps_status = format == NULL ? paramErr : CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
            format, 1, &pps, &pps_length, NULL, NULL);
        if (sps_status != noErr || pps_status != noErr || header_length < 1 || header_length > 4) {
            NSLog(@"VideoToolbox did not provide usable H.264 SPS/PPS data");
            free(temporary);
            ss_report_encode_error(output, source_frame_refcon, sps_status != noErr ? sps_status : (pps_status != noErr ? pps_status : paramErr));
            return;
        }
        nal_length_size = header_length;
        output.nalLengthSize = (uint8_t)header_length;
    }

    output.callback(
        output.context,
        (uint64_t)(uintptr_t)source_frame_refcon,
        noErr,
        (const uint8_t *)encoded_bytes,
        total_length,
        (uint8_t)nal_length_size,
        is_keyframe,
        sps,
        sps_length,
        pps,
        pps_length);
    free(temporary);
}

@implementation SSCaptureOutput
- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    (void)stream;
    NSLog(@"ScreenCaptureKit stream stopped: %@", error.localizedDescription);
    int32_t error_code = (int32_t)error.code;
    ss_report_encode_error(self, NULL, error_code != 0 ? error_code : paramErr);
}

- (void)stream:(SCStream *)stream didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer ofType:(SCStreamOutputType)type {
    (void)stream;
    if (type != SCStreamOutputTypeScreen || self.encoder == NULL) return;
    CVImageBufferRef image_buffer = CMSampleBufferGetImageBuffer(sampleBuffer);
    if (image_buffer == NULL) return;
    uint64_t capture_time_ns = self.clockCallback != NULL ? self.clockCallback(self.context) : 0;
    void *source_frame_refcon = (void *)(uintptr_t)capture_time_ns;
    CMTime pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer);
    NSDictionary *frame_options = nil;
    if (atomic_exchange_explicit(&self->forceKeyFrame, false, memory_order_acq_rel)) {
        frame_options = @{(__bridge NSString *)kVTEncodeFrameOptionKey_ForceKeyFrame: @YES};
    }
    VTEncodeInfoFlags flags = 0;
    OSStatus status = VTCompressionSessionEncodeFrame(
        self.encoder,
        image_buffer,
        pts,
        kCMTimeInvalid,
        (__bridge CFDictionaryRef)frame_options,
        source_frame_refcon,
        &flags);
    if (status != noErr) {
        NSLog(@"VideoToolbox rejected a captured frame: %d", (int)status);
        ss_report_encode_error(self, source_frame_refcon, status);
    }
}
@end

void *ss_capture_prepare(
    uint32_t max_width,
    uint32_t max_height,
    uint32_t fps,
    uint32_t bitrate,
    SSEncodedFrameCallback callback,
    SSHostClockCallback clock_callback,
    void *context,
    uint32_t *width_out,
    uint32_t *height_out,
    char *error_out,
    size_t error_capacity) {
    if (callback == NULL || clock_callback == NULL || context == NULL || fps == 0 || max_width < 2 || max_height < 2) {
        ss_set_error(error_out, error_capacity, @"invalid capture arguments");
        return NULL;
    }
    if (!CGPreflightScreenCaptureAccess() && !CGRequestScreenCaptureAccess()) {
        ss_set_error(error_out, error_capacity, @"Screen Recording permission was not granted to Second Screen Host");
        return NULL;
    }

    dispatch_semaphore_t content_ready = dispatch_semaphore_create(0);
    __block SCShareableContent *shareable_content = nil;
    __block NSError *content_error = nil;
    [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                               onScreenWindowsOnly:NO
                                                 completionHandler:^(SCShareableContent *content, NSError *error) {
        shareable_content = content;
        content_error = error;
        dispatch_semaphore_signal(content_ready);
    }];
    if (dispatch_semaphore_wait(content_ready, dispatch_time(DISPATCH_TIME_NOW, 15 * NSEC_PER_SEC)) != 0) {
        ss_set_error(error_out, error_capacity, @"timed out waiting for ScreenCaptureKit display access");
        return NULL;
    }
    if (shareable_content == nil) {
        ss_set_error(error_out, error_capacity, content_error.localizedDescription ?: @"no screen-capture permission or display available");
        return NULL;
    }
    CGDirectDisplayID primary_display_id = CGMainDisplayID();
    SCDisplay *display = nil;
    for (SCDisplay *candidate in shareable_content.displays) {
        if (candidate.displayID == primary_display_id) {
            display = candidate;
            break;
        }
    }
    if (display == nil || display.width <= 0 || display.height <= 0) {
        ss_set_error(error_out, error_capacity, @"ScreenCaptureKit could not find the primary display");
        return NULL;
    }

    double scale = fmin(1.0, fmin((double)max_width / display.width, (double)max_height / display.height));
    uint32_t width = ((uint32_t)floor(display.width * scale)) & ~1u;
    uint32_t height = ((uint32_t)floor(display.height * scale)) & ~1u;
    if (width < 2 || height < 2) {
        ss_set_error(error_out, error_capacity, @"the selected display is smaller than the capture minimum");
        return NULL;
    }

    SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:display excludingWindows:@[]];
    SCStreamConfiguration *configuration = [SCStreamConfiguration new];
    configuration.width = width;
    configuration.height = height;
    configuration.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
    configuration.showsCursor = YES;
    configuration.minimumFrameInterval = CMTimeMake(1, (int32_t)fps);
    configuration.queueDepth = 3;

    SSCaptureOutput *output = [SSCaptureOutput new];
    output.callback = callback;
    output.clockCallback = clock_callback;
    output.context = context;
    output.nalLengthSize = 4;
    atomic_init(&output->forceKeyFrame, false);
    NSDictionary *encoder_specification = @{
        (__bridge NSString *)kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: @YES,
        (__bridge NSString *)kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: @YES,
    };
    if (@available(macOS 11.3, *)) {
        NSMutableDictionary *spec = [encoder_specification mutableCopy];
        spec[(__bridge NSString *)kVTVideoEncoderSpecification_EnableLowLatencyRateControl] = @YES;
        encoder_specification = spec;
    }

    VTCompressionSessionRef encoder = NULL;
    OSStatus encoder_status = VTCompressionSessionCreate(
        kCFAllocatorDefault,
        (int32_t)width,
        (int32_t)height,
        kCMVideoCodecType_H264,
        (__bridge CFDictionaryRef)encoder_specification,
        NULL,
        kCFAllocatorDefault,
        ss_encoded_frame,
        (__bridge void *)output,
        &encoder);
    if (encoder_status != noErr || encoder == NULL) {
        ss_set_error(error_out, error_capacity, [NSString stringWithFormat:@"hardware H.264 encoder creation failed (%d)", (int)encoder_status]);
        return NULL;
    }

    OSStatus properties_status = noErr;
    properties_status = VTSessionSetProperty(encoder, kVTCompressionPropertyKey_RealTime, kCFBooleanTrue);
    if (properties_status == noErr) properties_status = VTSessionSetProperty(encoder, kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse);
    if (properties_status == noErr) {
        OSStatus delay_status = ss_set_number(encoder, kVTCompressionPropertyKey_MaxFrameDelayCount, 1);
        if (delay_status != noErr) {
            NSLog(@"VideoToolbox max frame delay limit unavailable (%d)", (int)delay_status);
        }
        if (@available(macOS 15.0, *)) {
            OSStatus maximum_rate_status = ss_set_number(encoder, kVTCompressionPropertyKey_MaximumRealTimeFrameRate, (int)fps);
            if (maximum_rate_status != noErr) {
                NSLog(@"VideoToolbox maximum real-time frame rate hint unavailable (%d)", (int)maximum_rate_status);
            }
        }
    }
    if (properties_status == noErr) properties_status = ss_set_number(encoder, kVTCompressionPropertyKey_ExpectedFrameRate, (int)fps);
    if (properties_status == noErr) properties_status = ss_set_number(encoder, kVTCompressionPropertyKey_MaxKeyFrameInterval, (int)fps);
    if (properties_status == noErr) {
        if (@available(macOS 13.0, *)) {
            OSStatus cbr_status = ss_set_number(encoder, kVTCompressionPropertyKey_ConstantBitRate, (int)bitrate);
            if (cbr_status != noErr) {
                NSLog(@"VideoToolbox constant bitrate unavailable; falling back to average bitrate (%d)", (int)cbr_status);
                properties_status = ss_set_average_bitrate_with_peak_cap(encoder, bitrate);
            } else {
                NSLog(@"VideoToolbox accepted constant bitrate target: %u bps", bitrate);
            }
        } else {
            NSLog(@"VideoToolbox constant bitrate requires macOS 13 or later; using average bitrate");
            properties_status = ss_set_average_bitrate_with_peak_cap(encoder, bitrate);
        }
    }
    if (properties_status != noErr) {
        VTCompressionSessionInvalidate(encoder);
        CFRelease(encoder);
        ss_set_error(error_out, error_capacity, [NSString stringWithFormat:@"VideoToolbox low-latency property setup failed (%d)", (int)properties_status]);
        return NULL;
    }
    OSStatus prepare_status = VTCompressionSessionPrepareToEncodeFrames(encoder);
    if (prepare_status != noErr) {
        VTCompressionSessionInvalidate(encoder);
        CFRelease(encoder);
        ss_set_error(error_out, error_capacity, [NSString stringWithFormat:@"VideoToolbox prepare failed (%d)", (int)prepare_status]);
        return NULL;
    }
    output.encoder = encoder;

    NSError *stream_error = nil;
    SCStream *stream = [[SCStream alloc] initWithFilter:filter configuration:configuration delegate:output];
    dispatch_queue_t sample_queue = dispatch_queue_create("dev.secondscreen.capture", DISPATCH_QUEUE_SERIAL);
    if (![stream addStreamOutput:output type:SCStreamOutputTypeScreen sampleHandlerQueue:sample_queue error:&stream_error]) {
        VTCompressionSessionInvalidate(encoder);
        CFRelease(encoder);
        ss_set_error(error_out, error_capacity, stream_error.localizedDescription ?: @"could not attach ScreenCaptureKit output");
        return NULL;
    }

    SSCaptureHandle *handle = [SSCaptureHandle new];
    handle.stream = stream;
    handle.output = output;
    handle.encoder = encoder;
    handle.sampleQueue = sample_queue;
    if (width_out != NULL) *width_out = width;
    if (height_out != NULL) *height_out = height;
    return (__bridge_retained void *)handle;
}

bool ss_capture_start(void *opaque_handle, char *error_out, size_t error_capacity) {
    if (opaque_handle == NULL) {
        ss_set_error(error_out, error_capacity, @"capture handle is null");
        return false;
    }
    SSCaptureHandle *handle = (__bridge SSCaptureHandle *)opaque_handle;
    dispatch_semaphore_t started = dispatch_semaphore_create(0);
    __block NSError *start_error = nil;
    [handle.stream startCaptureWithCompletionHandler:^(NSError *error) {
        start_error = error;
        dispatch_semaphore_signal(started);
    }];
    if (dispatch_semaphore_wait(started, dispatch_time(DISPATCH_TIME_NOW, 15 * NSEC_PER_SEC)) != 0) {
        ss_set_error(error_out, error_capacity, @"timed out starting ScreenCaptureKit");
        return false;
    }
    if (start_error != nil) {
        ss_set_error(error_out, error_capacity, start_error.localizedDescription);
        return false;
    }
    return true;
}

void ss_capture_stop(void *opaque_handle) {
    if (opaque_handle == NULL) return;
    SSCaptureHandle *handle = (__bridge_transfer SSCaptureHandle *)opaque_handle;
    if (handle.stream != nil) {
        dispatch_semaphore_t stopped = dispatch_semaphore_create(0);
        [handle.stream stopCaptureWithCompletionHandler:^(NSError *error) {
            if (error != nil) NSLog(@"ScreenCaptureKit stop returned: %@", error.localizedDescription);
            dispatch_semaphore_signal(stopped);
        }];
        dispatch_semaphore_wait(stopped, DISPATCH_TIME_FOREVER);
    }
    if (handle.encoder != NULL) {
        VTCompressionSessionCompleteFrames(handle.encoder, kCMTimeInvalid);
        VTCompressionSessionInvalidate(handle.encoder);
        CFRelease(handle.encoder);
        handle.encoder = NULL;
        handle.output.encoder = NULL;
    }
}

void ss_capture_request_keyframe(void *opaque_handle) {
    if (opaque_handle == NULL) return;
    SSCaptureHandle *handle = (__bridge SSCaptureHandle *)opaque_handle;
    if (handle.output != nil) {
        atomic_store_explicit(&handle.output->forceKeyFrame, true, memory_order_release);
    }
}

static bool ss_preflight_post_event_access(void) {
    if (CGPreflightPostEventAccess()) return true;
    static dispatch_once_t accessibility_request_once;
    dispatch_once(&accessibility_request_once, ^{
        (void)CGRequestPostEventAccess();
    });
    return false;
}

static const uint32_t SS_TABLET_DEVICE_ID = 0x5353;
static uint8_t ss_active_proximity_tool = 0;

static bool ss_post_proximity_event(uint8_t tool, bool entering) {
    if (tool == 0 || tool > 2) return false;
    CGEventRef event = CGEventCreate(NULL);
    if (event == NULL) return false;
    CGEventSetType(event, kCGEventTabletProximity);
    CGEventSetIntegerValueField(event, kCGTabletProximityEventDeviceID, SS_TABLET_DEVICE_ID);
    CGEventSetIntegerValueField(event, kCGTabletProximityEventPointerID, 0);
    CGEventSetIntegerValueField(
        event,
        kCGTabletProximityEventPointerType,
        tool == 2 ? NSPointingDeviceTypeEraser : NSPointingDeviceTypePen);
    CGEventSetIntegerValueField(event, kCGTabletProximityEventEnterProximity, entering ? 1 : 0);
    CGEventPost(kCGHIDEventTap, event);
    CFRelease(event);
    return true;
}

static bool ss_set_proximity_tool(uint8_t tool) {
    if (tool > 2) return false;
    if (ss_active_proximity_tool == tool) return true;
    if (ss_active_proximity_tool != 0) {
        if (!ss_post_proximity_event(ss_active_proximity_tool, false)) return false;
        ss_active_proximity_tool = 0;
    }
    if (tool != 0) {
        if (!ss_post_proximity_event(tool, true)) return false;
        ss_active_proximity_tool = tool;
    }
    return true;
}

static CGPoint ss_display_location(float normalized_x, float normalized_y) {
    CGRect display_bounds = CGDisplayBounds(CGMainDisplayID());
    return CGPointMake(
        display_bounds.origin.x + normalized_x * display_bounds.size.width,
        display_bounds.origin.y + normalized_y * display_bounds.size.height);
}

static void ss_set_tablet_metadata(
    CGEventRef event,
    uint8_t tool,
    uint32_t buttons,
    float normalized_x,
    float normalized_y,
    float pressure,
    float tilt_x,
    float tilt_y) {
    if (tool != 0) {
        // Quartz exposes tablet-point fields on mouse events. Applications may
        // still treat synthetic tablet metadata differently from a HID device.
        CGEventSetIntegerValueField(event, kCGMouseEventSubtype, kCGEventMouseSubtypeTabletPoint);
        CGEventSetIntegerValueField(event, kCGTabletEventDeviceID, 0x5353);
        CGEventSetIntegerValueField(event, kCGTabletEventPointX, (int64_t)llround(normalized_x * 65535.0));
        CGEventSetIntegerValueField(event, kCGTabletEventPointY, (int64_t)llround(normalized_y * 65535.0));
        CGEventSetIntegerValueField(event, kCGTabletEventPointButtons, buttons & 0xffffu);
        CGEventSetDoubleValueField(event, kCGTabletEventPointPressure, pressure);
        CGEventSetDoubleValueField(event, kCGTabletEventTiltX, tilt_x);
        CGEventSetDoubleValueField(event, kCGTabletEventTiltY, tilt_y);
    }
    CGEventSetDoubleValueField(event, kCGMouseEventPressure, pressure);
}

bool ss_post_pointer(
    uint8_t phase,
    uint8_t tool,
    uint32_t buttons,
    float normalized_x,
    float normalized_y,
    float pressure,
    float tilt_x,
    float tilt_y,
    uint32_t pointer_id) {
    (void)pointer_id;
    if (phase > 5 || tool > 2 || !isfinite(normalized_x) || !isfinite(normalized_y) ||
        !isfinite(pressure) || !isfinite(tilt_x) || !isfinite(tilt_y) ||
        normalized_x < 0.0f || normalized_x > 1.0f || normalized_y < 0.0f || normalized_y > 1.0f ||
        pressure < 0.0f || pressure > 1.0f || tilt_x < -1.0f || tilt_x > 1.0f ||
        tilt_y < -1.0f || tilt_y > 1.0f) {
        return false;
    }
    if (!ss_preflight_post_event_access()) return false;

    bool tip_contact = (buttons & 1u) != 0;
    bool primary_barrel = tool != 0 && (buttons & (1u << 1)) != 0;
    bool secondary_barrel = tool != 0 && (buttons & (1u << 2)) != 0;
    CGEventType event_type = kCGEventMouseMoved;
    switch (phase) {
        case 1:
            event_type = kCGEventLeftMouseDown;
            break;
        case 2:
            if (tip_contact) event_type = kCGEventLeftMouseDragged;
            else if (primary_barrel) event_type = kCGEventRightMouseDragged;
            else if (secondary_barrel) event_type = kCGEventOtherMouseDragged;
            break;
        case 3:
        case 4:
            event_type = kCGEventLeftMouseUp;
            break;
        case 0:
            if (primary_barrel) event_type = kCGEventRightMouseDragged;
            else if (secondary_barrel) event_type = kCGEventOtherMouseDragged;
            break;
        default:
            break;
    }

    CGMouseButton mouse_button = kCGMouseButtonLeft;
    if (event_type == kCGEventRightMouseDown || event_type == kCGEventRightMouseUp ||
        event_type == kCGEventRightMouseDragged) {
        mouse_button = kCGMouseButtonRight;
    } else if (event_type == kCGEventOtherMouseDown || event_type == kCGEventOtherMouseUp ||
               event_type == kCGEventOtherMouseDragged) {
        mouse_button = kCGMouseButtonCenter;
    }
    CGEventRef event = CGEventCreateMouseEvent(
        NULL, event_type, ss_display_location(normalized_x, normalized_y), mouse_button);
    if (event == NULL) return false;
    if (phase == 5) {
        if (ss_active_proximity_tool != 0 && ss_active_proximity_tool != tool &&
            !ss_set_proximity_tool(0)) {
            CFRelease(event);
            return false;
        }
    } else if (!ss_set_proximity_tool(tool)) {
        CFRelease(event);
        return false;
    }
    ss_set_tablet_metadata(
        event, tool, buttons, normalized_x, normalized_y, pressure, tilt_x, tilt_y);
    CGEventPost(kCGHIDEventTap, event);
    CFRelease(event);
    if (phase == 5 && ss_active_proximity_tool == tool && !ss_set_proximity_tool(0)) return false;
    return true;
}

bool ss_post_button(
    uint8_t button,
    uint8_t pressed,
    uint8_t tool,
    uint32_t buttons,
    float normalized_x,
    float normalized_y,
    float pressure,
    float tilt_x,
    float tilt_y) {
    if ((button != 1 && button != 2) || pressed > 1 || tool == 0 || tool > 2 ||
        !isfinite(normalized_x) || !isfinite(normalized_y) || !isfinite(pressure) ||
        !isfinite(tilt_x) || !isfinite(tilt_y) || normalized_x < 0.0f || normalized_x > 1.0f ||
        normalized_y < 0.0f || normalized_y > 1.0f || pressure < 0.0f || pressure > 1.0f ||
        tilt_x < -1.0f || tilt_x > 1.0f || tilt_y < -1.0f || tilt_y > 1.0f) {
        return false;
    }
    if (!ss_preflight_post_event_access()) return false;
    if (pressed && !ss_set_proximity_tool(tool)) return false;

    CGEventType event_type;
    CGMouseButton mouse_button;
    if (button == 1) {
        event_type = pressed ? kCGEventRightMouseDown : kCGEventRightMouseUp;
        mouse_button = kCGMouseButtonRight;
    } else {
        event_type = pressed ? kCGEventOtherMouseDown : kCGEventOtherMouseUp;
        mouse_button = kCGMouseButtonCenter;
    }
    CGEventRef event = CGEventCreateMouseEvent(
        NULL, event_type, ss_display_location(normalized_x, normalized_y), mouse_button);
    if (event == NULL) return false;
    ss_set_tablet_metadata(
        event, tool, buttons, normalized_x, normalized_y, pressure, tilt_x, tilt_y);
    CGEventPost(kCGHIDEventTap, event);
    CFRelease(event);
    return true;
}
