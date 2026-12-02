#import <AppKit/AppKit.h>
#import <AVFoundation/AVFoundation.h>
#import <ApplicationServices/ApplicationServices.h>
#import <IOKit/hidsystem/IOLLEvent.h>
#import <stdatomic.h>

static AVAudioEngine *engine;
static atomic_ulong frames;
static pid_t target;
static id monitor;

static void handleModifier(NSEvent *event) {
    if (event.keyCode != 61) return; // kVK_RightOption
    BOOL down = (event.modifierFlags & NX_DEVICERALTKEYMASK) != 0;
    if (down == (engine != nil)) return;
    NSRunningApplication *front = NSWorkspace.sharedWorkspace.frontmostApplication;
    if (down) {
        if (!AXIsProcessTrusted() ||
            [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio] != AVAuthorizationStatusAuthorized) {
            NSLog(@"Right Option ignored: grant Accessibility and Microphone access.");
            return;
        }
        engine = [AVAudioEngine new];
        AVAudioInputNode *input = engine.inputNode;
        AVAudioFormat *format = [input outputFormatForBus:0];
        if (!format.channelCount || !format.sampleRate) {
            NSLog(@"No active microphone");
            engine = nil;
            return;
        }
        atomic_store(&frames, 0);
        [input installTapOnBus:0 bufferSize:1024 format:format
                         block:^(AVAudioPCMBuffer *buffer, __unused AVAudioTime *when) {
            atomic_fetch_add(&frames, buffer.frameLength);
        }];
        NSError *error = nil;
        if (![engine startAndReturnError:&error]) {
            NSLog(@"Capture failed: %@", error);
            [input removeTapOnBus:0];
            engine = nil;
            return;
        }
        target = front.processIdentifier;
        NSLog(@"Right Option down, capture started");
        return;
    }
    [engine stop];
    [engine.inputNode removeTapOnBus:0];
    engine = nil;
    unsigned long count = atomic_load(&frames);
    NSLog(@"Right Option up, %lu microphone frames", count);
    if (!count || target <= 0 || target != front.processIdentifier) return;
    const UniChar text[] = u"OpenVoice test";
    for (int press = 1; press >= 0; press--) {
        CGEventRef key = CGEventCreateKeyboardEvent(NULL, 0, press);
        if (!key) return;
        CGEventSetFlags(key, 0);
        CGEventKeyboardSetUnicodeString(key, sizeof(text)/sizeof(text[0]) - 1, text);
        CGEventPostToPid(target, key);
        CFRelease(key);
    }
}

void start_monitor(void) {
    NSLog(@"Accessibility=%d microphone=%ld", AXIsProcessTrusted(),
          (long)[AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio]);
    if ([AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio] == AVAuthorizationStatusNotDetermined) {
        [AVCaptureDevice requestAccessForMediaType:AVMediaTypeAudio completionHandler:^(BOOL granted) {
            NSLog(@"Microphone granted=%d", granted);
        }];
    }
    monitor = [NSEvent addGlobalMonitorForEventsMatchingMask:NSEventMaskFlagsChanged
                                                    handler:^(NSEvent *event) { handleModifier(event); }];
}
