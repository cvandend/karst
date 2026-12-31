// The parts of karstd that talk to macOS: the picture of the screen, compressed by the Mac's
// own encoder, the mouse and keyboard, and the clipboard. The rest of karstd is Rust and calls
// the plain C functions at the bottom of each section.

#import <CoreImage/CoreImage.h>
#import <QuartzCore/QuartzCore.h>
#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <Carbon/Carbon.h>
#import <CoreMedia/CoreMedia.h>
#import <Foundation/Foundation.h>
#import <IOKit/pwr_mgt/IOPMLib.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <VideoToolbox/VideoToolbox.h>

typedef void (*karst_frame_fn)(void *ctx, const uint8_t *data, size_t len, int key, uint32_t time, int width, int height, int tookMs);
typedef void (*karst_stop_fn)(void *ctx, const char *why);

// ── The screen ──────────────────────────────────────────────────────────────

@interface KarstCapture : NSObject <SCStreamOutput, SCStreamDelegate>
@end

@implementation KarstCapture {
    @public
    void *_ctx;
    karst_frame_fn _frame;
    karst_stop_fn _stop;
    dispatch_queue_t _queue;
    SCStream *_stream;
    SCContentFilter *_filter;
    VTCompressionSessionRef _session;
    int _encW, _encH;         // the size the encoder was made for
    int _screenW, _screenH;   // the screen, in the units the pointer is counted in
    int _wantW, _wantH;       // the size the stream is asked to deliver
    int _bitrate, _fps;
    BOOL _keyNext, _ended;
    CVPixelBufferRef _last;   // the latest picture, to send again when a key frame is asked for
    CMTime _first;
    BOOL _hasFirst;
    CFAbsoluteTime _lastFed;  // when the encoder last got a picture
    BOOL _held;               // a new picture was held back because too much is waiting
    size_t _lastSize;         // how large the last compressed picture was
    NSMutableData *_out;
}

- (void)endWith:(NSString *)why {
    if (_ended) return;
    _ended = YES;
    _stop(_ctx, why.UTF8String);
}

- (void)sizeFor:(int)maxHeight {
    int w = _screenW, h = _screenH;
    if (maxHeight > 0 && maxHeight < h) {
        w = (int)((int64_t)w * maxHeight / h);
        h = maxHeight;
    }
    _wantW = MAX(w & ~1, 64);
    _wantH = MAX(h & ~1, 64);
}

- (SCStreamConfiguration *)configuration {
    SCStreamConfiguration *c = [SCStreamConfiguration new];
    c.width = _wantW;
    c.height = _wantH;
    c.minimumFrameInterval = CMTimeMake(1, MAX(_fps, 1));
    c.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
    // The phone draws the pointer itself.
    c.showsCursor = NO;
    c.queueDepth = 3;
    return c;
}

- (void)start {
    [SCShareableContent getShareableContentExcludingDesktopWindows:NO onScreenWindowsOnly:NO completionHandler:^(SCShareableContent *content, NSError *error) {
        dispatch_async(self->_queue, ^{
            if (error || content.displays.count == 0) {
                // -3801 is what macOS answers while Screen Recording is not allowed.
                BOOL denied = error && error.code == -3801;
                [self endWith:denied ? @"macOS has not allowed Karst to record the screen yet" : (error.localizedDescription ?: @"no screen was found")];
                return;
            }
            SCDisplay *display = content.displays.firstObject;
            for (SCDisplay *d in content.displays) {
                if (d.displayID == CGMainDisplayID()) display = d;
            }
            self->_filter = [[SCContentFilter alloc] initWithDisplay:display excludingWindows:@[]];
            self->_stream = [[SCStream alloc] initWithFilter:self->_filter configuration:[self configuration] delegate:self];
            NSError *e = nil;
            if (![self->_stream addStreamOutput:self type:SCStreamOutputTypeScreen sampleHandlerQueue:self->_queue error:&e]) {
                [self endWith:e.localizedDescription ?: @"the screen could not be read"];
                return;
            }
            [self->_stream startCaptureWithCompletionHandler:^(NSError *e2) {
                if (e2) dispatch_async(self->_queue, ^{ [self endWith:e2.localizedDescription]; });
            }];
        });
    }];
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    dispatch_async(_queue, ^{ [self endWith:error.localizedDescription ?: @"the capture stopped"]; });
}

static void karst_encoded(void *ref, void *frameRef, OSStatus status, VTEncodeInfoFlags flags, CMSampleBufferRef sample);

// What was made and has not left this Mac yet, in bits: counted by the Rust side from the
// phone's own reports.
extern double karst_in_flight(void);

- (double)waiting {
    return karst_in_flight();
}

// The encoder gives a picture that comes after a pause all the bits of that pause, and keeps
// exactly to this limit. So no fifth of a second may hold more than a fifth of a second's
// worth: one large picture cannot keep the pointer and the keys waiting behind it.
- (void)limitRate {
    if (!_session) return;
    int bytes = MAX(_bitrate / 40, 12000);
    NSArray *limits = @[ @(bytes), @(0.2) ];
    VTSessionSetProperty(_session, kVTCompressionPropertyKey_DataRateLimits, (__bridge CFArrayRef)limits);
}

- (BOOL)encoderFor:(int)w height:(int)h {
    if (_session && w == _encW && h == _encH) return YES;
    if (_session) {
        VTCompressionSessionInvalidate(_session);
        CFRelease(_session);
        _session = NULL;
    }
    // The low-latency mode keeps to the asked number of bits picture by picture.
    NSDictionary *spec = @{ (id)kVTVideoEncoderSpecification_EnableLowLatencyRateControl: @YES };
    OSStatus s = VTCompressionSessionCreate(NULL, w, h, kCMVideoCodecType_H264, (__bridge CFDictionaryRef)spec, NULL, NULL, karst_encoded, (__bridge void *)self, &_session);
    if (s != noErr) {
        s = VTCompressionSessionCreate(NULL, w, h, kCMVideoCodecType_H264, NULL, NULL, NULL, karst_encoded, (__bridge void *)self, &_session);
    }
    if (s != noErr) {
        [self endWith:[NSString stringWithFormat:@"the encoder could not be started (%d)", (int)s]];
        return NO;
    }
    VTSessionSetProperty(_session, kVTCompressionPropertyKey_RealTime, kCFBooleanTrue);
    VTSessionSetProperty(_session, kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse);
    VTSessionSetProperty(_session, kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel);
    // Key frames are made when the phone asks for one, not by the clock.
    VTSessionSetProperty(_session, kVTCompressionPropertyKey_MaxKeyFrameInterval, (__bridge CFNumberRef)@(100000));
    VTSessionSetProperty(_session, kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, (__bridge CFNumberRef)@(3600));
    VTSessionSetProperty(_session, kVTCompressionPropertyKey_ExpectedFrameRate, (__bridge CFNumberRef)@(_fps));
    VTSessionSetProperty(_session, kVTCompressionPropertyKey_AverageBitRate, (__bridge CFNumberRef)@(_bitrate));
    [self limitRate];
    VTCompressionSessionPrepareToEncodeFrames(_session);
    _encW = w;
    _encH = h;
    _keyNext = YES;
    return YES;
}

- (void)encode:(CVPixelBufferRef)pixels at:(CMTime)time {
    if (_ended) return;
    int w = (int)CVPixelBufferGetWidth(pixels), h = (int)CVPixelBufferGetHeight(pixels);
    if (![self encoderFor:w height:h]) return;
    // With much still on its way a new picture would only arrive late: it waits its turn.
    if (!_keyNext && [self waiting] > _bitrate * 0.3) {
        _held = YES;
        return;
    }
    _held = NO;
    _lastFed = CFAbsoluteTimeGetCurrent();
    if (!_hasFirst) {
        _first = time;
        _hasFirst = YES;
    }
    NSDictionary *options = _keyNext ? @{ (id)kVTEncodeFrameOptionKey_ForceKeyFrame: @YES } : nil;
    _keyNext = NO;
    VTCompressionSessionEncodeFrame(_session, pixels, time, kCMTimeInvalid, (__bridge CFDictionaryRef)options, NULL, NULL);
}

- (void)stream:(SCStream *)stream didOutputSampleBuffer:(CMSampleBufferRef)sample ofType:(SCStreamOutputType)type {
    if (type != SCStreamOutputTypeScreen || !CMSampleBufferIsValid(sample)) return;
    // A screen that did not change comes as a sample without a picture.
    NSArray *attachments = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, false);
    NSNumber *status = attachments.firstObject[SCStreamFrameInfoStatus];
    if (status && status.integerValue != SCFrameStatusComplete) return;
    CVPixelBufferRef pixels = CMSampleBufferGetImageBuffer(sample);
    if (!pixels) return;
    CVPixelBufferRetain(pixels);
    if (_last) CVPixelBufferRelease(_last);
    _last = pixels;
    [self encode:pixels at:CMSampleBufferGetPresentationTimeStamp(sample)];
}

- (void)encoded:(CMSampleBufferRef)sample {
    if (_ended) return;
    CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sample, false);
    BOOL key = YES;
    if (attachments && CFArrayGetCount(attachments) > 0) {
        CFDictionaryRef d = CFArrayGetValueAtIndex(attachments, 0);
        key = !CFDictionaryContainsKey(d, kCMSampleAttachmentKey_NotSync) || CFDictionaryGetValue(d, kCMSampleAttachmentKey_NotSync) == kCFBooleanFalse;
    }
    static const uint8_t mark[4] = { 0, 0, 0, 1 };
    [_out setLength:0];
    CMFormatDescriptionRef format = CMSampleBufferGetFormatDescription(sample);
    if (key && format) {
        // A key frame carries what a decoder needs to begin: the two parameter sets.
        size_t count = 0;
        CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format, 0, NULL, NULL, &count, NULL);
        for (size_t i = 0; i < count; i++) {
            const uint8_t *set = NULL;
            size_t size = 0;
            if (CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format, i, &set, &size, NULL, NULL) == noErr) {
                [_out appendBytes:mark length:4];
                [_out appendBytes:set length:size];
            }
        }
    }
    CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sample);
    size_t total = block ? CMBlockBufferGetDataLength(block) : 0;
    if (total == 0) return;
    size_t at = _out.length;
    [_out setLength:at + total];
    uint8_t *bytes = (uint8_t *)_out.mutableBytes + at;
    if (CMBlockBufferCopyDataBytes(block, 0, total, bytes) != noErr) return;
    // The encoder writes each part's length in front of it; the stream wants a mark there.
    size_t i = 0;
    while (i + 4 <= total) {
        uint32_t len = ((uint32_t)bytes[i] << 24) | ((uint32_t)bytes[i + 1] << 16) | ((uint32_t)bytes[i + 2] << 8) | bytes[i + 3];
        memcpy(bytes + i, mark, 4);
        i += 4 + (size_t)len;
    }
    CMTime t = CMTimeSubtract(CMSampleBufferGetPresentationTimeStamp(sample), _first);
    double seconds = CMTimeGetSeconds(t);
    if (!(seconds >= 0)) seconds = 0;
    _lastSize = _out.length;
    // The picture's own time is that of the Mac's clock when the screen was read.
    double took = CMTimeGetSeconds(CMTimeSubtract(CMClockGetTime(CMClockGetHostTimeClock()), CMSampleBufferGetPresentationTimeStamp(sample)));
    int tookMs = took > 0 && took < 600 ? (int)(took * 1000.0) : 0;
    _frame(_ctx, _out.bytes, _out.length, key, (uint32_t)(uint64_t)(seconds * 90000.0), _encW, _encH, tookMs);
}

static void karst_encoded(void *ref, void *frameRef, OSStatus status, VTEncodeInfoFlags flags, CMSampleBufferRef sample) {
    if (status != noErr || !sample || !CMSampleBufferDataIsReady(sample)) return;
    KarstCapture *capture = (__bridge KarstCapture *)ref;
    CFRetain(sample);
    dispatch_async(capture->_queue, ^{
        [capture encoded:sample];
        CFRelease(sample);
    });
}

- (void)update:(int)maxHeight bitrate:(int)bitrate fps:(int)fps key:(BOOL)key {
    if (_ended) return;
    BOOL reconfigure = NO;
    if (fps != _fps) {
        _fps = fps;
        reconfigure = YES;
        if (_session) VTSessionSetProperty(_session, kVTCompressionPropertyKey_ExpectedFrameRate, (__bridge CFNumberRef)@(_fps));
    }
    if (bitrate != _bitrate) {
        _bitrate = bitrate;
        if (_session) VTSessionSetProperty(_session, kVTCompressionPropertyKey_AverageBitRate, (__bridge CFNumberRef)@(_bitrate));
        [self limitRate];
    }
    int w = _wantW, h = _wantH;
    [self sizeFor:maxHeight];
    if (w != _wantW || h != _wantH) reconfigure = YES;
    if (reconfigure && _stream) {
        [_stream updateConfiguration:[self configuration] completionHandler:^(NSError *e) {}];
    }
    if (key) {
        _keyNext = YES;
        // On a screen that stands still no new picture would come to carry the key frame.
        if (_last && (int)CVPixelBufferGetWidth(_last) == _encW) {
            [self encode:_last at:CMClockGetTime(CMClockGetHostTimeClock())];
        }
    }
}

// A screen that stands still brings no new pictures, and the one the phone has stays as
// rough as it was first sent. So it is sent again: each time it gets
// sharper, and the phone sees that the connection is alive. Sharpening waits until what was
// made before has left, and a picture that was held back goes as soon as there is room.
- (void)again {
    if (_ended) return;
    if (_last && (int)CVPixelBufferGetWidth(_last) == _encW) {
        double waiting = [self waiting];
        // While the last picture was still large there is more to sharpen: it goes again at
        // once. A sharp one only goes twice a second.
        size_t small = (size_t)MIN(MAX(_bitrate / MAX(_fps, 1) / 32, 300), 1500);
        double pause = _lastSize > small ? 1.0 / MAX(_fps, 1) : 0.5;
        BOOL still = CFAbsoluteTimeGetCurrent() - _lastFed > pause && waiting < _bitrate * 0.1;
        if (still || (_held && waiting <= _bitrate * 0.3)) {
            [self encode:_last at:CMClockGetTime(CMClockGetHostTimeClock())];
        }
    }
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 30 * NSEC_PER_MSEC), _queue, ^{ [self again]; });
}

- (void)shutDown {
    _ended = YES;
    SCStream *stream = _stream;
    _stream = nil;
    if (stream) [stream stopCaptureWithCompletionHandler:^(NSError *e) {}];
    if (_session) {
        VTCompressionSessionInvalidate(_session);
        CFRelease(_session);
        _session = NULL;
    }
    if (_last) {
        CVPixelBufferRelease(_last);
        _last = NULL;
    }
}
@end

void karst_screen(int *w, int *h) {
    CGDirectDisplayID d = CGMainDisplayID();
    *w = (int)CGDisplayPixelsWide(d);
    *h = (int)CGDisplayPixelsHigh(d);
}

void *karst_capture_start(void *ctx, karst_frame_fn frame, karst_stop_fn stop, int maxHeight, int bitrate, int fps) {
    KarstCapture *c = [KarstCapture new];
    c->_ctx = ctx;
    c->_frame = frame;
    c->_stop = stop;
    c->_queue = dispatch_queue_create("karst.capture", DISPATCH_QUEUE_SERIAL);
    c->_bitrate = bitrate;
    c->_fps = fps;
    c->_out = [NSMutableData dataWithCapacity:1 << 20];
    karst_screen(&c->_screenW, &c->_screenH);
    [c sizeFor:maxHeight];
    dispatch_async(c->_queue, ^{ [c again]; });
    [c start];
    return (__bridge_retained void *)c;
}

void karst_capture_update(void *handle, int maxHeight, int bitrate, int fps, int key) {
    KarstCapture *c = (__bridge KarstCapture *)handle;
    dispatch_async(c->_queue, ^{ [c update:maxHeight bitrate:bitrate fps:fps key:key != 0]; });
}

// After this returns, neither of the two functions given at the start is called again.
void karst_capture_stop(void *handle) {
    KarstCapture *c = (__bridge_transfer KarstCapture *)handle;
    dispatch_sync(c->_queue, ^{ [c shutDown]; });
}

// ── Sound ───────────────────────────────────────────────────────────────────

typedef void (*karst_sound_fn)(void *ctx, const int16_t *samples, int count);

// What the Mac plays, read by a stream of its own beside the one for the picture, so sound can
// be switched on and off without touching the picture. macOS 13 and later.
API_AVAILABLE(macos(13.0))
@interface KarstSound : NSObject <SCStreamOutput, SCStreamDelegate>
@end

API_AVAILABLE(macos(13.0))
@implementation KarstSound {
    @public
    void *_ctx;
    karst_sound_fn _heard;
    karst_stop_fn _stop;
    dispatch_queue_t _queue;
    SCStream *_stream;
    BOOL _ended;
    NSMutableData *_out;
}

- (void)endWith:(NSString *)why {
    if (_ended) return;
    _ended = YES;
    _stop(_ctx, why.UTF8String);
}

- (void)start {
    [SCShareableContent getShareableContentExcludingDesktopWindows:NO onScreenWindowsOnly:NO completionHandler:^(SCShareableContent *content, NSError *error) {
        dispatch_async(self->_queue, ^{
            if (self->_ended) return;
            if (error || content.displays.count == 0) {
                [self endWith:error.localizedDescription ?: @"no screen was found"];
                return;
            }
            SCStreamConfiguration *c = [SCStreamConfiguration new];
            c.capturesAudio = YES;
            c.sampleRate = 48000;
            c.channelCount = 2;
            c.excludesCurrentProcessAudio = YES;
            // A stream cannot be without a picture: this one is as small and slow as it gets,
            // and nobody looks at it.
            c.width = 2;
            c.height = 2;
            c.minimumFrameInterval = CMTimeMake(10, 1);
            c.showsCursor = NO;
            SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:content.displays.firstObject excludingWindows:@[]];
            self->_stream = [[SCStream alloc] initWithFilter:filter configuration:c delegate:self];
            NSError *e = nil;
            if (![self->_stream addStreamOutput:self type:SCStreamOutputTypeAudio sampleHandlerQueue:self->_queue error:&e]) {
                [self endWith:e.localizedDescription ?: @"no sound output could be added"];
                return;
            }
            [self->_stream startCaptureWithCompletionHandler:^(NSError *e2) {
                if (e2) dispatch_async(self->_queue, ^{ [self endWith:e2.localizedDescription]; });
            }];
        });
    }];
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    dispatch_async(_queue, ^{ [self endWith:error.localizedDescription ?: @"the capture stopped"]; });
}

- (void)stream:(SCStream *)stream didOutputSampleBuffer:(CMSampleBufferRef)sample ofType:(SCStreamOutputType)type {
    if (type != SCStreamOutputTypeAudio || _ended || !CMSampleBufferIsValid(sample)) return;
    CMFormatDescriptionRef format = CMSampleBufferGetFormatDescription(sample);
    const AudioStreamBasicDescription *d = format ? CMAudioFormatDescriptionGetStreamBasicDescription(format) : NULL;
    if (!d) return;
    BOOL real = (d->mFormatFlags & kAudioFormatFlagIsFloat) != 0;
    if (d->mFormatID != kAudioFormatLinearPCM || (int)d->mSampleRate != 48000 || d->mChannelsPerFrame < 1 || d->mBitsPerChannel != (real ? 32 : 16)) {
        [self endWith:[NSString stringWithFormat:@"macOS gives the sound in a form Karst does not read (%d Hz, %d bits, %d channels)", (int)d->mSampleRate, (int)d->mBitsPerChannel, (int)d->mChannelsPerFrame]];
        return;
    }
    size_t need = 0;
    CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(sample, &need, NULL, 0, NULL, NULL, 0, NULL);
    if (need == 0) return;
    AudioBufferList *list = malloc(need);
    CMBlockBufferRef block = NULL;
    if (CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(sample, NULL, list, need, NULL, NULL, kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment, &block) != noErr) {
        free(list);
        return;
    }
    // Left and right come each in a row of their own, or in turn in one row.
    BOOL apart = (d->mFormatFlags & kAudioFormatFlagIsNonInterleaved) != 0;
    int channels = (int)d->mChannelsPerFrame;
    int width = real ? 4 : 2;
    size_t frames = (size_t)CMSampleBufferGetNumSamples(sample);
    BOOL fits = YES;
    if (apart) {
        if (list->mNumberBuffers < (UInt32)MIN(channels, 2)) fits = NO;
        for (UInt32 i = 0; fits && i < list->mNumberBuffers; i++) {
            if (!list->mBuffers[i].mData || list->mBuffers[i].mDataByteSize < frames * width) fits = NO;
        }
    } else if (list->mNumberBuffers < 1 || !list->mBuffers[0].mData || list->mBuffers[0].mDataByteSize < frames * width * channels) {
        fits = NO;
    }
    if (fits && frames > 0) {
        [_out setLength:frames * 2 * sizeof(int16_t)];
        int16_t *out = (int16_t *)_out.mutableBytes;
        for (int side = 0; side < 2; side++) {
            // One channel only: both ears get it.
            int from = side < channels ? side : 0;
            const uint8_t *row = apart ? (const uint8_t *)list->mBuffers[from].mData : (const uint8_t *)list->mBuffers[0].mData + from * width;
            size_t step = apart ? width : (size_t)width * channels;
            for (size_t f = 0; f < frames; f++) {
                const uint8_t *at = row + f * step;
                if (real) {
                    float v;
                    memcpy(&v, at, 4);
                    long n = lrintf(v * 32767.0f);
                    out[f * 2 + side] = (int16_t)MAX(-32768, MIN(32767, n));
                } else {
                    memcpy(&out[f * 2 + side], at, 2);
                }
            }
        }
        _heard(_ctx, out, (int)(frames * 2));
    }
    if (block) CFRelease(block);
    free(list);
}

- (void)shutDown {
    _ended = YES;
    SCStream *stream = _stream;
    _stream = nil;
    if (stream) [stream stopCaptureWithCompletionHandler:^(NSError *e) {}];
}
@end

int karst_sound_available(void) {
    if (@available(macOS 13.0, *)) return 1;
    return 0;
}

// The samples come as 48 kHz, left and right in turn; count is the number of values.
void *karst_sound_start(void *ctx, karst_sound_fn heard, karst_stop_fn stop) {
    if (@available(macOS 13.0, *)) {
        KarstSound *s = [KarstSound new];
        s->_ctx = ctx;
        s->_heard = heard;
        s->_stop = stop;
        s->_queue = dispatch_queue_create("karst.sound", DISPATCH_QUEUE_SERIAL);
        s->_out = [NSMutableData dataWithCapacity:1 << 14];
        [s start];
        return (__bridge_retained void *)s;
    }
    return NULL;
}

// After this returns, neither of the two functions given at the start is called again.
void karst_sound_stop(void *handle) {
    if (@available(macOS 13.0, *)) {
        KarstSound *s = (__bridge_transfer KarstSound *)handle;
        dispatch_sync(s->_queue, ^{ [s shutDown]; });
    }
}

// ── What macOS has allowed ──────────────────────────────────────────────────

// Bit 1: the screen may be recorded. Bit 2: the mouse and keyboard may be used.
int karst_access(void) {
    return (CGPreflightScreenCaptureAccess() ? 1 : 0) | (CGPreflightPostEventAccess() ? 2 : 0);
}

// Makes macOS list Karst under Screen Recording and Accessibility, and ask the person there.
void karst_ask_access(void) {
    if (!CGPreflightScreenCaptureAccess()) CGRequestScreenCaptureAccess();
    if (!CGPreflightPostEventAccess()) {
        CGRequestPostEventAccess();
        AXIsProcessTrustedWithOptions((__bridge CFDictionaryRef) @{ (__bridge id)kAXTrustedCheckOptionPrompt: @YES });
    }
}

int karst_displays(void) {
    uint32_t count = 0;
    CGGetOnlineDisplayList(0, NULL, &count);
    return (int)count;
}

// Wakes a sleeping screen and keeps the Mac awake for a while, as a key press would.
void karst_awake(void) {
    static IOPMAssertionID assertion = 0;
    IOPMAssertionDeclareUserActivity(CFSTR("Karst session"), kIOPMUserActiveLocal, &assertion);
}

// A Mac that a network packet woke is only half awake and falls asleep again within seconds.
// This holds it for a while, without lighting the screen: time for the phone to say hello.
void karst_stay_up(int seconds) {
    static IOPMAssertionID held = 0;
    if (held) IOPMAssertionRelease(held);
    held = 0;
    IOPMAssertionCreateWithDescription(kIOPMAssertionTypePreventSystemSleep, CFSTR("Karst is waiting for a phone"), NULL, NULL, NULL,
                                       (CFTimeInterval)seconds, kIOPMAssertionTimeoutActionRelease, &held);
}

// While a phone is connected the Mac must not fall asleep under it.
void karst_in_session(int on) {
    static IOPMAssertionID held = 0;
    if (on && !held) {
        IOPMAssertionCreateWithName(kIOPMAssertionTypePreventUserIdleSystemSleep, kIOPMAssertionLevelOn, CFSTR("A phone is connected to Karst"), &held);
    } else if (!on && held) {
        IOPMAssertionRelease(held);
        held = 0;
    }
}

// ── The menu bar ────────────────────────────────────────────────────────────

typedef int (*karst_pair_fn)(char *out, int size);
// Asks karstd something, as the karst command does: the answer's length, or 0 without one.
typedef int (*karst_ask_fn)(const char *request, char *out, int size);

// The Karst mark in one colour, for the menu bar: the rock, with the two screens and the line
// between them in front of it. macOS colours it to suit a light or a dark menu bar.
static NSImage *karst_mark(void) {
    NSImage *image = [NSImage imageWithSize:NSMakeSize(18, 18) flipped:YES drawingHandler:^BOOL(NSRect r) {
        CGContextRef g = NSGraphicsContext.currentContext.CGContext;
        CGContextScaleCTM(g, 0.18, 0.18);
        CGContextTranslateCTM(g, 0, -1);
        CGMutablePathRef rock = CGPathCreateMutable();
        CGPathMoveToPoint(rock, NULL, 10, 82);
        CGPathAddLineToPoint(rock, NULL, 34, 30);
        CGPathAddLineToPoint(rock, NULL, 45, 43);
        CGPathAddLineToPoint(rock, NULL, 59, 16);
        CGPathAddLineToPoint(rock, NULL, 90, 82);
        CGPathCloseSubpath(rock);
        CGContextSetRGBFillColor(g, 0, 0, 0, 1);
        CGContextAddPath(g, rock);
        CGContextFillPath(g);
        CGPathRelease(rock);
        void (^front)(CGFloat) = ^(CGFloat grow) {
            CGContextFillRect(g, CGRectInset(CGRectMake(26, 58, 48, 10), 0, -grow));
            CGPathRef left = CGPathCreateWithRoundedRect(CGRectInset(CGRectMake(8, 52, 28, 22), -grow, -grow), 3, 3, NULL);
            CGPathRef right = CGPathCreateWithRoundedRect(CGRectInset(CGRectMake(64, 52, 28, 22), -grow, -grow), 3, 3, NULL);
            CGContextAddPath(g, left);
            CGContextAddPath(g, right);
            CGContextFillPath(g);
            CGPathRelease(left);
            CGPathRelease(right);
        };
        // A gap around the screens sets them off from the rock.
        CGContextSetBlendMode(g, kCGBlendModeDestinationOut);
        front(5);
        CGContextSetBlendMode(g, kCGBlendModeNormal);
        front(0);
        return YES;
    }];
    image.template = YES;
    return image;
}

@interface KarstTray : NSObject <NSTableViewDataSource, NSTableViewDelegate>
@end

@implementation KarstTray {
    NSStatusItem *_item;
    NSMenuItem *_status;
    NSWindow *_window;
    NSString *_code;
    NSString *_log;
    karst_pair_fn _pair;
    karst_pair_fn _check;
    karst_ask_fn _ask;
    // The services window: what paired devices may reach through this Mac.
    NSWindow *_servicesWindow;
    NSArray *_services;
    NSTableView *_table;
    NSTextField *_name;
    NSTextField *_url;
    NSTextField *_dir;
    NSButton *_remove;
    // Services: the button that adds or saves, the ones that move a service, and the one that
    // lets go of the picked service.
    NSButton *_add;
    NSButton *_up;
    NSButton *_down;
    NSButton *_fresh;
    // The paired devices window: who may connect to this Mac.
    NSWindow *_devicesWindow;
    NSArray *_devices;
    NSTableView *_devicesTable;
    NSButton *_unpair;
}

- (instancetype)initWithVersion:(NSString *)version log:(NSString *)log pair:(karst_pair_fn)pair check:(karst_pair_fn)check ask:(karst_ask_fn)ask {
    self = [super init];
    _log = log;
    _pair = pair;
    _check = check;
    _ask = ask;
    _services = @[];
    _devices = @[];
    _item = [NSStatusBar.systemStatusBar statusItemWithLength:NSSquareStatusItemLength];
    _item.button.image = karst_mark();
    _item.button.toolTip = @"Karst";
    NSMenu *menu = [NSMenu new];
    menu.autoenablesItems = NO;
    _status = [menu addItemWithTitle:@"Karst is starting…" action:nil keyEquivalent:@""];
    _status.enabled = NO;
    [menu addItem:NSMenuItem.separatorItem];
    [menu addItemWithTitle:@"Pair a new phone…" action:@selector(pair:) keyEquivalent:@""].target = self;
    [menu addItemWithTitle:@"Paired devices…" action:@selector(devices:) keyEquivalent:@""].target = self;
    [menu addItemWithTitle:@"Services…" action:@selector(services:) keyEquivalent:@""].target = self;
    [menu addItemWithTitle:@"Check for updates" action:@selector(checkForUpdates:) keyEquivalent:@""].target = self;
    [menu addItemWithTitle:@"Show the log" action:@selector(showLog:) keyEquivalent:@""].target = self;
    [menu addItem:NSMenuItem.separatorItem];
    [menu addItemWithTitle:[@"Karst v" stringByAppendingString:version] action:nil keyEquivalent:@""].enabled = NO;
    [menu addItemWithTitle:@"Quit Karst" action:@selector(quitKarst:) keyEquivalent:@""].target = self;
    _item.menu = menu;
    return self;
}

- (void)status:(NSString *)text {
    _status.title = text;
}

- (void)showLog:(id)sender {
    [NSWorkspace.sharedWorkspace openURL:[NSURL fileURLWithPath:_log]];
}

// The answer may take a few seconds, so it is fetched beside the menu and shown when it is in.
// Stops Karst until it is opened again or the next sign-in. launchd started it and would start
// it again after a plain exit, so it is launchd that is asked to let go of it.
- (void)quitKarst:(id)sender {
    NSAlert *alert = [NSAlert new];
    alert.messageText = @"Quit Karst?";
    alert.informativeText = @"This Mac can't be reached until Karst is opened again or you sign in again.";
    [alert addButtonWithTitle:@"Quit"];
    [alert addButtonWithTitle:@"Cancel"];
    [NSApp activateIgnoringOtherApps:YES];
    if ([alert runModal] != NSAlertFirstButtonReturn) return;
    const char *name = getenv("XPC_SERVICE_NAME");
    NSString *label = name && *name && strcmp(name, "0") != 0 && strncmp(name, "application.", 12) != 0 ? [NSString stringWithUTF8String:name] : nil;
    if (label) {
        NSTask *task = [NSTask new];
        task.executableURL = [NSURL fileURLWithPath:@"/bin/launchctl"];
        task.arguments = @[@"bootout", [NSString stringWithFormat:@"gui/%u/%@", getuid(), label]];
        [task launchAndReturnError:nil];
        [task waitUntilExit];
    }
    // Not started by launchd, or it did not end this process: a plain exit.
    exit(0);
}

- (void)checkForUpdates:(id)sender {
    karst_pair_fn check = _check;
    if (!check) return;
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        char buf[512];
        NSString *text = check(buf, sizeof buf) > 0 ? [NSString stringWithUTF8String:buf] : @"Karst couldn't check for updates right now. Please try again later.";
        dispatch_async(dispatch_get_main_queue(), ^{
            NSAlert *alert = [NSAlert new];
            alert.messageText = text;
            [NSApp activateIgnoringOtherApps:YES];
            [alert runModal];
        });
    });
}

- (void)copyCode:(id)sender {
    [NSPasteboard.generalPasteboard clearContents];
    [NSPasteboard.generalPasteboard setString:_code forType:NSPasteboardTypeString];
    ((NSButton *)sender).title = @"The code is copied";
}

- (void)pair:(id)sender {
    char buf[512];
    if (!_pair || _pair(buf, sizeof buf) <= 0) {
        NSAlert *alert = [NSAlert new];
        alert.messageText = @"Karst couldn't make a pairing code.";
        alert.informativeText = @"Please try again in a moment.";
        [NSApp activateIgnoringOtherApps:YES];
        [alert runModal];
        return;
    }
    _code = [NSString stringWithUTF8String:buf];
    // The same picture the Windows tray shows: the code with "karst:" in front.
    CIFilter *filter = [CIFilter filterWithName:@"CIQRCodeGenerator"];
    [filter setValue:[[@"karst:" stringByAppendingString:_code] dataUsingEncoding:NSUTF8StringEncoding] forKey:@"inputMessage"];
    [filter setValue:@"M" forKey:@"inputCorrectionLevel"];
    CIImage *small = filter.outputImage;
    CGFloat side = 260, scale = floor(side / small.extent.size.width);
    NSCIImageRep *rep = [NSCIImageRep imageRepWithCIImage:[small imageByApplyingTransform:CGAffineTransformMakeScale(scale, scale)]];
    NSImage *picture = [[NSImage alloc] initWithSize:rep.size];
    [picture addRepresentation:rep];

    NSImageView *view = [NSImageView imageViewWithImage:picture];
    view.wantsLayer = YES;
    view.layer.backgroundColor = NSColor.whiteColor.CGColor;
    view.layer.cornerRadius = 10;
    NSTextField *title = [NSTextField wrappingLabelWithString:@"Open Karst on your phone, tap “Add a computer” and scan this code. It works once, for 15 minutes."];
    title.alignment = NSTextAlignmentCenter;
    NSButton *copy = [NSButton buttonWithTitle:@"Copy the code" target:self action:@selector(copyCode:)];
    NSStackView *stack = [NSStackView stackViewWithViews:@[title, view, copy]];
    stack.orientation = NSUserInterfaceLayoutOrientationVertical;
    stack.spacing = 16;
    stack.edgeInsets = NSEdgeInsetsMake(24, 28, 24, 28);
    [view.widthAnchor constraintEqualToConstant:side + 24].active = YES;
    [view.heightAnchor constraintEqualToConstant:side + 24].active = YES;
    [title.widthAnchor constraintEqualToConstant:side + 24].active = YES;

    if (!_window) {
        _window = [[NSWindow alloc] initWithContentRect:NSMakeRect(0, 0, 340, 440) styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable backing:NSBackingStoreBuffered defer:NO];
        _window.title = @"Pair a new phone";
        _window.releasedWhenClosed = NO;
    }
    _window.contentView = stack;
    [_window setContentSize:stack.fittingSize];
    [_window center];
    [NSApp activateIgnoringOtherApps:YES];
    [_window makeKeyAndOrderFront:nil];
}

// ── The services window ─────────────────────────────────────────────────────

- (NSString *)ask:(NSString *)request {
    if (!_ask) return nil;
    int size = 1 << 17;
    char *buf = malloc(size);
    NSString *answer = _ask(request.UTF8String, buf, size) > 0 ? [NSString stringWithUTF8String:buf] : nil;
    free(buf);
    return answer;
}

- (NSArray *)listed {
    return [self list:@"services"];
}

- (NSArray *)list:(NSString *)what {
    NSString *reply = [self ask:what];
    id list = reply ? [NSJSONSerialization JSONObjectWithData:[reply dataUsingEncoding:NSUTF8StringEncoding] options:0 error:nil] : nil;
    return [list isKindOfClass:NSArray.class] ? list : @[];
}

- (void)reloadServices {
    _services = [self listed];
    [_table reloadData];
    [self pickedChanged];
}

// karstd's reasons start small, as they do in the terminal.
- (void)problem:(NSString *)reply {
    [self problem:reply in:_servicesWindow];
}

- (void)problem:(NSString *)reply in:(NSWindow *)window {
    NSString *why = [reply hasPrefix:@"error "] ? [reply substringFromIndex:6] : @"no answer from Karst";
    NSAlert *alert = [NSAlert new];
    alert.messageText = [[[why substringToIndex:1].uppercaseString stringByAppendingString:[why substringFromIndex:1]] stringByAppendingString:@"."];
    [alert beginSheetModalForWindow:window completionHandler:nil];
}

- (void)addService:(id)sender {
    NSCharacterSet *blank = NSCharacterSet.whitespaceAndNewlineCharacterSet;
    NSString *name = [_name.stringValue stringByTrimmingCharactersInSet:blank];
    NSString *url = [_url.stringValue stringByTrimmingCharactersInSet:blank];
    if (!name.length || !url.length) {
        [_servicesWindow makeFirstResponder:name.length ? _url : _name];
        return;
    }
    NSString *dir = [_dir.stringValue stringByTrimmingCharactersInSet:blank];
    // With a service picked its entry is changed; otherwise a new one is added.
    NSDictionary *old = [self pickedService];
    NSDictionary *what = old ? @{@"id": old[@"id"] ?: @"", @"name": name, @"url": url, @"dir": dir} : @{@"name": name, @"url": url, @"dir": dir};
    NSData *json = [NSJSONSerialization dataWithJSONObject:what options:0 error:nil];
    NSString *reply = [self ask:[(old ? @"service-change " : @"service-add ") stringByAppendingString:[[NSString alloc] initWithData:json encoding:NSUTF8StringEncoding]]];
    if (!reply || [reply hasPrefix:@"error"]) {
        [self problem:reply];
        return;
    }
    [self reloadServices];
    [self freshService:nil];
}

// The service that is picked in the list, if one is.
- (NSDictionary *)pickedService {
    NSInteger row = _table.selectedRow;
    if (row < 0 || row >= (NSInteger)_services.count || ![_services[row] isKindOfClass:NSDictionary.class]) return nil;
    return _services[row];
}

// A service picked in the list is in the fields, to be changed and saved. Without one the
// fields are for a new service.
- (void)pickedChanged {
    NSDictionary *service = [self pickedService];
    NSInteger row = _table.selectedRow;
    _remove.enabled = service != nil;
    _fresh.enabled = service != nil;
    _up.enabled = service != nil && row > 0;
    _down.enabled = service != nil && row < (NSInteger)_services.count - 1;
    _add.title = service ? @"Save" : @"Add";
    if (service) {
        _name.stringValue = [service[@"name"] isKindOfClass:NSString.class] ? service[@"name"] : @"";
        _url.stringValue = [service[@"url"] isKindOfClass:NSString.class] ? service[@"url"] : @"";
        _dir.stringValue = [service[@"dir"] isKindOfClass:NSString.class] ? service[@"dir"] : @"";
    }
}

// Nothing picked and empty fields: ready for a new service.
- (void)freshService:(id)sender {
    [_table deselectAll:nil];
    _name.stringValue = @"";
    _url.stringValue = @"";
    _dir.stringValue = @"";
    [self pickedChanged];
    [_servicesWindow makeFirstResponder:_name];
}

// Moves the picked service one place up or down, and keeps it picked.
- (void)moveService:(NSButton *)sender {
    NSDictionary *service = [self pickedService];
    if (!service) return;
    NSString *ident = service[@"id"] ?: @"";
    NSData *json = [NSJSONSerialization dataWithJSONObject:@{@"id": ident, @"by": @(sender == _up ? -1 : 1)} options:0 error:nil];
    NSString *reply = [self ask:[@"service-move " stringByAppendingString:[[NSString alloc] initWithData:json encoding:NSUTF8StringEncoding]]];
    if (!reply || [reply hasPrefix:@"error"]) [self problem:reply];
    [self reloadServices];
    NSUInteger at = [_services indexOfObjectPassingTest:^BOOL(id s, NSUInteger i, BOOL *stop) { return [s isKindOfClass:NSDictionary.class] && [s[@"id"] isEqual:ident]; }];
    if (at != NSNotFound) [_table selectRowIndexes:[NSIndexSet indexSetWithIndex:at] byExtendingSelection:NO];
    [self pickedChanged];
}

- (void)removeService:(id)sender {
    NSInteger row = _table.selectedRow;
    if (row < 0 || row >= (NSInteger)_services.count) return;
    NSDictionary *service = _services[row];
    NSAlert *alert = [NSAlert new];
    alert.messageText = [NSString stringWithFormat:@"Remove %@?", service[@"name"]];
    [alert addButtonWithTitle:@"Remove"];
    [alert addButtonWithTitle:@"Cancel"];
    [alert beginSheetModalForWindow:_servicesWindow completionHandler:^(NSModalResponse answer) {
        if (answer != NSAlertFirstButtonReturn) return;
        // The list may have changed since it was shown: the place is looked up again by id.
        NSArray *now = [self listed];
        for (NSUInteger i = 0; i < now.count; i++) {
            if (![now[i] isKindOfClass:NSDictionary.class] || ![now[i][@"id"] isEqual:service[@"id"]]) continue;
            NSString *reply = [self ask:[NSString stringWithFormat:@"service-remove %lu", (unsigned long)(i + 1)]];
            [self reloadServices];
            if (!reply || [reply hasPrefix:@"error"]) [self problem:reply];
            return;
        }
        [self reloadServices];
    }];
}

- (NSInteger)numberOfRowsInTableView:(NSTableView *)table {
    return table == _devicesTable ? _devices.count : _services.count;
}

- (NSView *)tableView:(NSTableView *)table viewForTableColumn:(NSTableColumn *)column row:(NSInteger)row {
    NSTextField *label = [table makeViewWithIdentifier:column.identifier owner:self];
    if (!label) {
        label = [NSTextField labelWithString:@""];
        label.identifier = column.identifier;
        label.lineBreakMode = NSLineBreakByTruncatingMiddle;
    }
    NSArray *rows = table == _devicesTable ? _devices : _services;
    id service = row < (NSInteger)rows.count ? rows[row] : nil;
    id value = [service isKindOfClass:NSDictionary.class] ? service[column.identifier] : nil;
    label.stringValue = [value isKindOfClass:NSString.class] ? value : @"";
    // A terminal's folder to start in follows its address.
    id dir = table == _table && [column.identifier isEqualToString:@"url"] && [service isKindOfClass:NSDictionary.class] ? service[@"dir"] : nil;
    if ([dir isKindOfClass:NSString.class] && [dir length]) label.stringValue = [NSString stringWithFormat:@"%@  in %@", label.stringValue, dir];
    return label;
}

- (void)tableViewSelectionDidChange:(NSNotification *)note {
    if (note.object == _table) [self pickedChanged];
    _unpair.enabled = _devicesTable.selectedRow >= 0;
}

// ── The paired devices window ───────────────────────────────────────────────

- (void)reloadDevices {
    _devices = [self list:@"devices"];
    [_devicesTable reloadData];
    _unpair.enabled = NO;
}

- (void)removeDevice:(id)sender {
    NSInteger row = _devicesTable.selectedRow;
    if (row < 0 || row >= (NSInteger)_devices.count || ![_devices[row] isKindOfClass:NSDictionary.class]) return;
    NSDictionary *device = _devices[row];
    // The devices it passed this Mac on to go with it, and those they passed it on to: karstd
    // names them all.
    NSArray *with = [device[@"with"] isKindOfClass:NSArray.class] ? device[@"with"] : @[];
    NSAlert *alert = [NSAlert new];
    if (with.count) {
        alert.alertStyle = NSAlertStyleCritical;
        alert.messageText = [NSString stringWithFormat:@"Remove %@ and the %lu device%@ it added?", device[@"name"], (unsigned long)with.count, with.count == 1 ? @"" : @"s"];
        alert.informativeText = [@"\u2022 " stringByAppendingString:[with componentsJoinedByString:@"\n\u2022 "]];
    } else {
        alert.messageText = [NSString stringWithFormat:@"Remove %@?", device[@"name"]];
    }
    [alert addButtonWithTitle:@"Remove"];
    [alert addButtonWithTitle:@"Cancel"];
    [alert beginSheetModalForWindow:_devicesWindow completionHandler:^(NSModalResponse answer) {
        if (answer != NSAlertFirstButtonReturn) return;
        NSString *reply = [self ask:[@"device-remove " stringByAppendingString:device[@"tag"]]];
        [self reloadDevices];
        if (!reply || [reply hasPrefix:@"error"]) [self problem:reply in:self->_devicesWindow];
    }];
}

- (void)devices:(id)sender {
    if (!_devicesWindow) {
        _devicesTable = [NSTableView new];
        for (NSArray *c in @[@[@"name", @"Name", @190], @[@"day", @"Paired", @100], @[@"by", @"Added by", @130]]) {
            NSTableColumn *column = [[NSTableColumn alloc] initWithIdentifier:c[0]];
            column.title = c[1];
            column.width = [c[2] doubleValue];
            column.editable = NO;
            [_devicesTable addTableColumn:column];
        }
        _devicesTable.dataSource = self;
        _devicesTable.delegate = self;
        _devicesTable.allowsMultipleSelection = NO;
        _devicesTable.usesAlternatingRowBackgroundColors = YES;
        NSScrollView *scroll = [NSScrollView new];
        scroll.documentView = _devicesTable;
        scroll.hasVerticalScroller = YES;
        scroll.borderType = NSBezelBorder;
        [scroll.widthAnchor constraintEqualToConstant:440].active = YES;
        [scroll.heightAnchor constraintEqualToConstant:200].active = YES;
        NSTextField *about = [NSTextField labelWithString:@"Allowed to connect to this Mac."];
        _unpair = [NSButton buttonWithTitle:@"Remove" target:self action:@selector(removeDevice:)];
        NSView *gap = [NSView new];
        [gap setContentHuggingPriority:1 forOrientation:NSLayoutConstraintOrientationHorizontal];
        // As in the Windows tray: Remove, then Close at the far right. Esc closes too.
        NSButton *close = [NSButton buttonWithTitle:@"Close" target:nil action:@selector(performClose:)];
        close.keyEquivalent = @"\033";
        NSStackView *under = [NSStackView stackViewWithViews:@[gap, _unpair, close]];
        [under.widthAnchor constraintEqualToConstant:440].active = YES;
        NSStackView *stack = [NSStackView stackViewWithViews:@[about, scroll, under]];
        stack.orientation = NSUserInterfaceLayoutOrientationVertical;
        stack.alignment = NSLayoutAttributeLeading;
        stack.spacing = 10;
        stack.edgeInsets = NSEdgeInsetsMake(18, 20, 20, 20);
        _devicesWindow = [[NSWindow alloc] initWithContentRect:NSMakeRect(0, 0, 480, 320) styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable backing:NSBackingStoreBuffered defer:NO];
        _devicesWindow.title = @"Karst paired devices";
        _devicesWindow.releasedWhenClosed = NO;
        _devicesWindow.contentView = stack;
        [_devicesWindow setContentSize:stack.fittingSize];
        [_devicesWindow center];
    }
    [self reloadDevices];
    [NSApp activateIgnoringOtherApps:YES];
    [_devicesWindow makeKeyAndOrderFront:nil];
}

// For tests, one step every two seconds: "Name|address" is typed and added, "-" removes the
// first of the list and says yes to the question.
- (void)trySteps:(NSArray<NSString *> *)steps at:(NSUInteger)i {
    if (i >= steps.count) return;
    NSString *step = steps[i];
    NSArray<NSString *> *parts = [step componentsSeparatedByString:@"|"];
    if (parts.count == 2) {
        _name.stringValue = parts[0];
        _url.stringValue = parts[1];
        [self addService:nil];
    } else if ([step isEqualToString:@"-"]) {
        [_table selectRowIndexes:[NSIndexSet indexSetWithIndex:0] byExtendingSelection:NO];
        [self removeService:nil];
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC), dispatch_get_main_queue(), ^{
            NSWindow *sheet = self->_servicesWindow.attachedSheet;
            if (sheet) [self->_servicesWindow endSheet:sheet returnCode:NSAlertFirstButtonReturn];
        });
    } else if ([step isEqualToString:@"devices"]) {
        [self devices:nil];
    } else if ([step isEqualToString:@"unpair"]) {
        [_devicesTable selectRowIndexes:[NSIndexSet indexSetWithIndex:0] byExtendingSelection:NO];
        [self removeDevice:nil];
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC), dispatch_get_main_queue(), ^{
            NSWindow *sheet = self->_devicesWindow.attachedSheet;
            if (sheet) [self->_devicesWindow endSheet:sheet returnCode:NSAlertFirstButtonReturn];
        });
    } else if ([step hasPrefix:@"shot:"]) {
        // A picture of the window's inside, drawn by the window itself.
        NSView *view = (_devicesWindow.visible ? _devicesWindow : _servicesWindow).contentView;
        NSBitmapImageRep *rep = [view bitmapImageRepForCachingDisplayInRect:view.bounds];
        [view cacheDisplayInRect:view.bounds toBitmapImageRep:rep];
        [[rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}] writeToFile:[step substringFromIndex:5] atomically:YES];
    } else if ([step isEqualToString:@"ok"]) {
        NSWindow *sheet = _servicesWindow.attachedSheet;
        if (sheet) [_servicesWindow endSheet:sheet returnCode:NSAlertFirstButtonReturn];
    }
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{ [self trySteps:steps at:i + 1]; });
}

- (void)services:(id)sender {
    if (!_servicesWindow) {
        _table = [NSTableView new];
        for (NSArray *c in @[@[@"name", @"Name", @150], @[@"url", @"Address", @270]]) {
            NSTableColumn *column = [[NSTableColumn alloc] initWithIdentifier:c[0]];
            column.title = c[1];
            column.width = [c[2] doubleValue];
            column.editable = NO;
            [_table addTableColumn:column];
        }
        _table.dataSource = self;
        _table.delegate = self;
        _table.allowsMultipleSelection = NO;
        _table.usesAlternatingRowBackgroundColors = YES;
        NSScrollView *scroll = [NSScrollView new];
        scroll.documentView = _table;
        scroll.hasVerticalScroller = YES;
        scroll.borderType = NSBezelBorder;
        [scroll.widthAnchor constraintEqualToConstant:440].active = YES;
        [scroll.heightAnchor constraintEqualToConstant:170].active = YES;

        NSTextField *about = [NSTextField labelWithString:@"Reachable from paired devices through this Mac."];
        _remove = [NSButton buttonWithTitle:@"Remove" target:self action:@selector(removeService:)];
        _name = [NSTextField textFieldWithString:@""];
        _name.placeholderString = @"Home Assistant";
        _url = [NSTextField textFieldWithString:@""];
        _url.placeholderString = @"http://192.168.1.10:8123";
        NSTextField *hint = [NSTextField labelWithString:@"http://, https://, ssh:// or tcp://host:port\nterminal: or terminal:command"];
        _dir = [NSTextField textFieldWithString:@""];
        _dir.placeholderString = @"Terminal folder, optional";
        hint.textColor = NSColor.secondaryLabelColor;
        hint.font = [NSFont systemFontOfSize:NSFont.smallSystemFontSize];
        _add = [NSButton buttonWithTitle:@"Add" target:self action:@selector(addService:)];
        _add.keyEquivalent = @"\r";
        // Add or Save, then Close at the far right, as in the Windows tray. Esc closes too.
        NSButton *close = [NSButton buttonWithTitle:@"Close" target:nil action:@selector(performClose:)];
        close.keyEquivalent = @"\033";
        NSStackView *add = [NSStackView stackViewWithViews:@[_add, close]];
        NSGridView *grid = [NSGridView gridViewWithViews:@[
            @[[NSTextField labelWithString:@"Name"], _name],
            @[[NSTextField labelWithString:@"Address"], _url],
            @[NSGridCell.emptyContentView, hint],
            @[[NSTextField labelWithString:@"Start in"], _dir],
            @[NSGridCell.emptyContentView, add],
        ]];
        grid.rowSpacing = 8;
        [grid columnAtIndex:0].xPlacement = NSGridCellPlacementTrailing;
        grid.rowAlignment = NSGridRowAlignmentFirstBaseline;
        [grid cellForView:add].xPlacement = NSGridCellPlacementTrailing;
        [_name.widthAnchor constraintEqualToConstant:370].active = YES;
        [_url.widthAnchor constraintEqualToConstant:370].active = YES;
        [_dir.widthAnchor constraintEqualToConstant:370].active = YES;
        _name.nextKeyView = _url;
        _url.nextKeyView = _dir;

        // Remove sits under the list's right end.
        NSView *gap = [NSView new];
        [gap setContentHuggingPriority:1 forOrientation:NSLayoutConstraintOrientationHorizontal];
        // Under the list: moving the picked service at the left, New and Remove at the right.
        _up = [NSButton buttonWithTitle:@"Up" target:self action:@selector(moveService:)];
        _down = [NSButton buttonWithTitle:@"Down" target:self action:@selector(moveService:)];
        _fresh = [NSButton buttonWithTitle:@"New" target:self action:@selector(freshService:)];
        NSStackView *under = [NSStackView stackViewWithViews:@[_up, _down, gap, _fresh, _remove]];
        [under.widthAnchor constraintEqualToConstant:440].active = YES;
        NSStackView *stack = [NSStackView stackViewWithViews:@[about, scroll, under, grid]];
        stack.orientation = NSUserInterfaceLayoutOrientationVertical;
        stack.alignment = NSLayoutAttributeLeading;
        stack.spacing = 10;
        [stack setCustomSpacing:18 afterView:under];
        stack.edgeInsets = NSEdgeInsetsMake(18, 20, 20, 20);

        _servicesWindow = [[NSWindow alloc] initWithContentRect:NSMakeRect(0, 0, 480, 420) styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable backing:NSBackingStoreBuffered defer:NO];
        _servicesWindow.title = @"Karst services";
        _servicesWindow.releasedWhenClosed = NO;
        _servicesWindow.contentView = stack;
        [_servicesWindow setContentSize:stack.fittingSize];
        [_servicesWindow center];
    }
    [self reloadServices];
    [NSApp activateIgnoringOtherApps:YES];
    [_servicesWindow makeKeyAndOrderFront:nil];
    [_servicesWindow makeFirstResponder:_name];
}
@end

static KarstTray *g_tray;

// Shows in the menu what Karst is doing. May be called from any thread.
void karst_tray_status(const char *text) {
    NSString *s = [NSString stringWithUTF8String:text ?: ""];
    if (!g_tray) return;
    dispatch_async(dispatch_get_main_queue(), ^{ [g_tray status:s]; });
}

// The pairing window, as "Pair a new phone…" in the menu opens it. From any thread.
void karst_show_pair(void) {
    if (!g_tray) return;
    dispatch_async(dispatch_get_main_queue(), ^{ [g_tray pair:nil]; });
}

// A message before Karst has a menu bar icon: the first start of the app from the disk image.
void karst_alert(const char *title, const char *text) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        NSAlert *alert = [NSAlert new];
        alert.messageText = [NSString stringWithUTF8String:title ?: ""];
        alert.informativeText = [NSString stringWithUTF8String:text ?: ""];
        [NSApp activateIgnoringOtherApps:YES];
        [alert runModal];
    }
}

// The main thread has to serve macOS: for the menu bar, the keyboard layout and the like.
void karst_run_main(const char *version, const char *log, karst_pair_fn pair, karst_pair_fn check, karst_ask_fn ask, int tray) {
    // At the sign-in screen there is no menu bar to sit in.
    if (!tray) {
        CFRunLoopRun();
        for (;;) sleep(3600);
    }
    @autoreleasepool {
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        // No menu of its own is on screen, but the keys of one are wanted in the windows:
        // without it nothing can be pasted into a field.
        NSMenu *bar = [NSMenu new];
        NSMenu *window = [NSMenu new];
        [window addItemWithTitle:@"Close" action:@selector(performClose:) keyEquivalent:@"w"];
        [bar addItemWithTitle:@"" action:nil keyEquivalent:@""].submenu = window;
        NSMenu *edit = [[NSMenu alloc] initWithTitle:@"Edit"];
        [edit addItemWithTitle:@"Undo" action:NSSelectorFromString(@"undo:") keyEquivalent:@"z"];
        [edit addItemWithTitle:@"Cut" action:@selector(cut:) keyEquivalent:@"x"];
        [edit addItemWithTitle:@"Copy" action:@selector(copy:) keyEquivalent:@"c"];
        [edit addItemWithTitle:@"Paste" action:@selector(paste:) keyEquivalent:@"v"];
        [edit addItemWithTitle:@"Select All" action:@selector(selectAll:) keyEquivalent:@"a"];
        [bar addItemWithTitle:@"Edit" action:nil keyEquivalent:@""].submenu = edit;
        NSApp.mainMenu = bar;
        g_tray = [[KarstTray alloc] initWithVersion:[NSString stringWithUTF8String:version] log:[NSString stringWithUTF8String:log] pair:pair check:check ask:ask];
        // For tests: the window without a click in the menu bar.
        const char *show = getenv("KARST_SHOW_SERVICES");
        if (show) {
            NSString *steps = [NSString stringWithUTF8String:show];
            dispatch_async(dispatch_get_main_queue(), ^{ [g_tray services:nil]; [g_tray trySteps:[steps componentsSeparatedByString:@";"] at:0]; });
        }
        [NSApp run];
    }
    for (;;) sleep(3600);
}

// ── Mouse and keyboard ──────────────────────────────────────────────────────

static CGEventFlags g_flags = 0;       // the modifier keys the phone holds down
static int g_buttons = 0;              // bit per mouse button that is down
static CGPoint g_at;
static int g_clicks[3];
static CFAbsoluteTime g_clickTime[3];
static CGPoint g_clickAt[3];
static const CGEventFlags MODIFIERS = kCGEventFlagMaskShift | kCGEventFlagMaskControl | kCGEventFlagMaskAlternate | kCGEventFlagMaskCommand;

static void post(CGEventRef e, CGEventFlags flags) {
    if (!e) return;
    CGEventSetFlags(e, (CGEventGetFlags(e) & ~MODIFIERS) | flags);
    CGEventPost(kCGHIDEventTap, e);
    CFRelease(e);
}

void karst_cursor(int *x, int *y) {
    CGEventRef e = CGEventCreate(NULL);
    CGPoint p = CGEventGetLocation(e);
    CFRelease(e);
    *x = (int)p.x;
    *y = (int)p.y;
}

void karst_mouse_move(int x, int y) {
    g_at = CGPointMake(x, y);
    CGEventType type = kCGEventMouseMoved;
    CGMouseButton button = kCGMouseButtonLeft;
    if (g_buttons & 1) type = kCGEventLeftMouseDragged;
    else if (g_buttons & 2) { type = kCGEventRightMouseDragged; button = kCGMouseButtonRight; }
    else if (g_buttons & 4) { type = kCGEventOtherMouseDragged; button = kCGMouseButtonCenter; }
    post(CGEventCreateMouseEvent(NULL, type, g_at, button), g_flags);
}

// button: 0 left, 1 right, 2 middle.
void karst_mouse_button(int button, int down) {
    if (button < 0 || button > 2) return;
    static const CGEventType downs[3] = { kCGEventLeftMouseDown, kCGEventRightMouseDown, kCGEventOtherMouseDown };
    static const CGEventType ups[3] = { kCGEventLeftMouseUp, kCGEventRightMouseUp, kCGEventOtherMouseUp };
    static const CGMouseButton buttons[3] = { kCGMouseButtonLeft, kCGMouseButtonRight, kCGMouseButtonCenter };
    if (down) {
        // macOS wants to be told that a click is the second or third in a row.
        CFAbsoluteTime now = CFAbsoluteTimeGetCurrent();
        BOOL again = now - g_clickTime[button] < 0.45 && fabs(g_at.x - g_clickAt[button].x) < 6 && fabs(g_at.y - g_clickAt[button].y) < 6;
        g_clicks[button] = again ? g_clicks[button] + 1 : 1;
        g_clickTime[button] = now;
        g_clickAt[button] = g_at;
        g_buttons |= 1 << button;
    } else {
        g_buttons &= ~(1 << button);
    }
    CGEventRef e = CGEventCreateMouseEvent(NULL, down ? downs[button] : ups[button], g_at, buttons[button]);
    if (e) CGEventSetIntegerValueField(e, kCGMouseEventClickState, MAX(g_clicks[button], 1));
    post(e, g_flags);
}

void karst_wheel(int dy, int dx) {
    post(CGEventCreateScrollWheelEvent(NULL, kCGScrollEventUnitPixel, 2, dy, dx), g_flags);
}

static CGEventFlags flag_of(int keycode) {
    switch (keycode) {
        case kVK_Shift: case kVK_RightShift: return kCGEventFlagMaskShift;
        case kVK_Control: case kVK_RightControl: return kCGEventFlagMaskControl;
        case kVK_Option: case kVK_RightOption: return kCGEventFlagMaskAlternate;
        case kVK_Command: case kVK_RightCommand: return kCGEventFlagMaskCommand;
        default: return 0;
    }
}

void karst_key(int keycode, int down) {
    CGEventFlags flag = flag_of(keycode);
    if (flag) g_flags = down ? (g_flags | flag) : (g_flags & ~flag);
    post(CGEventCreateKeyboardEvent(NULL, (CGKeyCode)keycode, down != 0), g_flags);
}

// Which modifier keys the phone holds down: 1 shift, 2 control, 4 option, 8 command.
int karst_held(void) {
    return ((g_flags & kCGEventFlagMaskShift) ? 1 : 0) | ((g_flags & kCGEventFlagMaskControl) ? 2 : 0) | ((g_flags & kCGEventFlagMaskAlternate) ? 4 : 0) | ((g_flags & kCGEventFlagMaskCommand) ? 8 : 0);
}

// Text is typed with the real keys of the Mac's keyboard layout where it has them: a password
// field may take nothing else. For every character: the key, and whether shift or option.
static NSMutableDictionary<NSNumber *, NSNumber *> *g_layout;
static CFAbsoluteTime g_layoutRead;

static void read_layout(void) {
    NSMutableDictionary *map = [NSMutableDictionary new];
    TISInputSourceRef source = TISCopyCurrentKeyboardLayoutInputSource();
    CFDataRef data = source ? TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData) : NULL;
    if (data) {
        const UCKeyboardLayout *layout = (const UCKeyboardLayout *)CFDataGetBytePtr(data);
        static const UInt32 states[4] = { 0, shiftKey >> 8, optionKey >> 8, (shiftKey | optionKey) >> 8 };
        // The plainest way to a character wins: no modifier before shift before option.
        for (int s = 3; s >= 0; s--) {
            for (int code = 127; code >= 0; code--) {
                if (code == kVK_Return || code == kVK_Tab || code == kVK_Delete || code == kVK_Escape || code >= kVK_F5) continue;
                UInt32 dead = 0;
                UniChar chars[4];
                UniCharCount len = 0;
                if (UCKeyTranslate(layout, (UInt16)code, kUCKeyActionDown, states[s], LMGetKbdType(), kUCKeyTranslateNoDeadKeysMask, &dead, 4, &len, chars) == noErr && len == 1 && chars[0] >= 32 && chars[0] != 127) {
                    map[@(chars[0])] = @(code | (s << 8));
                }
            }
        }
    }
    if (source) CFRelease(source);
    g_layout = map;
    g_layoutRead = CFAbsoluteTimeGetCurrent();
}

void karst_text(const uint16_t *units, int count) {
    if (!g_layout || CFAbsoluteTimeGetCurrent() - g_layoutRead > 20) {
        if ([NSThread isMainThread]) read_layout();
        else dispatch_sync(dispatch_get_main_queue(), ^{ read_layout(); });
    }
    for (int i = 0; i < count; i++) {
        NSNumber *found = g_layout[@(units[i])];
        BOOL pair = units[i] >= 0xD800 && units[i] < 0xDC00 && i + 1 < count;
        if (found && !pair) {
            int v = found.intValue, code = v & 0xFF, state = v >> 8;
            CGEventFlags flags = ((state & 1) ? kCGEventFlagMaskShift : 0) | ((state & 2) ? kCGEventFlagMaskAlternate : 0);
            post(CGEventCreateKeyboardEvent(NULL, (CGKeyCode)code, true), flags);
            post(CGEventCreateKeyboardEvent(NULL, (CGKeyCode)code, false), flags);
        } else {
            // No key makes this character: it is handed over as it is.
            int n = pair ? 2 : 1;
            for (int down = 1; down >= 0; down--) {
                CGEventRef e = CGEventCreateKeyboardEvent(NULL, 0, down != 0);
                if (e) CGEventKeyboardSetUnicodeString(e, n, units + i);
                post(e, 0);
            }
            if (pair) i++;
        }
        // Programs lose characters that arrive faster than any hand could type them.
        usleep(2500);
    }
}

// ── Clipboard ───────────────────────────────────────────────────────────────

long karst_clip_count(void) {
    return (long)[NSPasteboard generalPasteboard].changeCount;
}

// The text on the clipboard, to be given back to karst_free; NULL when there is none.
char *karst_clip_get(void) {
    @autoreleasepool {
        NSString *s = [[NSPasteboard generalPasteboard] stringForType:NSPasteboardTypeString];
        return s ? strdup(s.UTF8String) : NULL;
    }
}

void karst_clip_set(const char *text) {
    @autoreleasepool {
        NSString *s = [NSString stringWithUTF8String:text];
        if (!s) return;
        NSPasteboard *board = [NSPasteboard generalPasteboard];
        [board clearContents];
        [board setString:s forType:NSPasteboardTypeString];
    }
}

void karst_free(void *p) {
    free(p);
}
