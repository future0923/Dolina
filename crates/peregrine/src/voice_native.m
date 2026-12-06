#import <AppKit/AppKit.h>
#import <AVFoundation/AVFoundation.h>
#import <Speech/Speech.h>

enum Access {
    AccessUnavailable = -2,
    AccessDenied = -1,
    AccessNeedsConsent = 0,
    AccessReady = 1,
};

enum Phase {
    PhaseIdle = 0,
    PhaseAuthorizing = 1,
    PhaseAuthorized = 2,
    PhaseRecording = 3,
    PhaseFinishing = 4,
    PhaseComplete = 5,
    PhaseDenied = 6,
    PhaseFailed = 7,
};

int peregrine_voice_access(void) {
    NSBundle *bundle = NSBundle.mainBundle;
    if (![bundle.bundleURL.pathExtension isEqualToString:@"app"] ||
        ![bundle objectForInfoDictionaryKey:@"NSMicrophoneUsageDescription"] ||
        ![bundle objectForInfoDictionaryKey:@"NSSpeechRecognitionUsageDescription"]) {
        return AccessUnavailable;
    }
    AVAuthorizationStatus mic = [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio];
    SFSpeechRecognizerAuthorizationStatus speech = SFSpeechRecognizer.authorizationStatus;
    if (mic == AVAuthorizationStatusDenied || mic == AVAuthorizationStatusRestricted ||
        speech == SFSpeechRecognizerAuthorizationStatusDenied || speech == SFSpeechRecognizerAuthorizationStatusRestricted) {
        return AccessDenied;
    }
    if (mic == AVAuthorizationStatusAuthorized && speech == SFSpeechRecognizerAuthorizationStatusAuthorized) {
        return AccessReady;
    }
    return AccessNeedsConsent;
}

@interface PeregrineVoice : NSObject
@property(nonatomic) enum Phase phase;
@property(nonatomic, strong) AVAudioEngine *engine;
@property(nonatomic, strong) SFSpeechRecognizer *recognizer;
@property(nonatomic, strong) SFSpeechAudioBufferRecognitionRequest *request;
@property(nonatomic, strong) SFSpeechRecognitionTask *task;
@property(nonatomic, copy) NSString *transcript;
@property(nonatomic) BOOL hasTap;
@property(nonatomic) BOOL hasFinal;
- (void)stopInput;
- (void)abort;
- (void)fail;
@end

@implementation PeregrineVoice
- (void)stopInput {
    if (self.hasTap) {
        [self.engine.inputNode removeTapOnBus:0];
        self.hasTap = NO;
    }
    [self.engine stop];
    self.engine = nil;
}
- (void)abort {
    [self stopInput];
    [self.task cancel];
    self.task = nil;
    self.recognizer = nil;
    self.request = nil;
    self.transcript = nil;
    self.hasFinal = NO;
    self.phase = PhaseIdle;
}
- (void)fail {
    [self abort];
    self.phase = PhaseFailed;
}
@end

static SFSpeechRecognizer *systemRecognizer(void) {
    NSLocale *preferred = [NSLocale localeWithLocaleIdentifier:NSLocale.preferredLanguages.firstObject ?: NSLocale.currentLocale.localeIdentifier];
    NSLocale *system = NSLocale.currentLocale;
    NSString *language = preferred.languageCode;
    NSArray<NSLocale *> *supported = [[SFSpeechRecognizer.supportedLocales allObjects] sortedArrayUsingComparator:
        ^NSComparisonResult(NSLocale *left, NSLocale *right) {
            return [left.localeIdentifier compare:right.localeIdentifier];
        }];
    NSLocale *fallback = nil;
    for (NSLocale *locale in supported) {
        if (![locale.languageCode isEqualToString:language]) continue;
        if ([locale.localeIdentifier isEqualToString:preferred.localeIdentifier]) {
            return [[SFSpeechRecognizer alloc] initWithLocale:locale];
        }
        if (!fallback || [locale.countryCode isEqualToString:(preferred.countryCode ?: system.countryCode)]) fallback = locale;
    }
    return fallback ? [[SFSpeechRecognizer alloc] initWithLocale:fallback] : nil;
}

void *peregrine_voice_open(void) {
    return (__bridge_retained void *)[[PeregrineVoice alloc] init];
}

void peregrine_voice_close(void *handle) {
    PeregrineVoice *voice = (__bridge_transfer PeregrineVoice *)handle;
    [voice abort];
}

static void requestSpeech(PeregrineVoice *voice) {
    if (voice.phase != PhaseAuthorizing) return;
    if (SFSpeechRecognizer.authorizationStatus == SFSpeechRecognizerAuthorizationStatusAuthorized) {
        voice.phase = PhaseAuthorized;
        return;
    }
    if (SFSpeechRecognizer.authorizationStatus != SFSpeechRecognizerAuthorizationStatusNotDetermined) {
        voice.phase = PhaseDenied;
        return;
    }
    __weak PeregrineVoice *target = voice;
    [SFSpeechRecognizer requestAuthorization:^(SFSpeechRecognizerAuthorizationStatus authorization) {
        dispatch_async(dispatch_get_main_queue(), ^{
            PeregrineVoice *active = target;
            if (active && active.phase == PhaseAuthorizing) {
                active.phase = authorization == SFSpeechRecognizerAuthorizationStatusAuthorized ? PhaseAuthorized : PhaseDenied;
            }
        });
    }];
}

void peregrine_voice_authorize(void *handle) {
    PeregrineVoice *voice = (__bridge PeregrineVoice *)handle;
    switch (peregrine_voice_access()) {
        case AccessReady: voice.phase = PhaseAuthorized; return;
        case AccessDenied: voice.phase = PhaseDenied; return;
        case AccessUnavailable: voice.phase = PhaseFailed; return;
    }
    voice.phase = PhaseAuthorizing;
    if ([AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio] == AVAuthorizationStatusAuthorized) {
        requestSpeech(voice);
        return;
    }
    __weak PeregrineVoice *target = voice;
    [AVCaptureDevice requestAccessForMediaType:AVMediaTypeAudio completionHandler:^(BOOL granted) {
        dispatch_async(dispatch_get_main_queue(), ^{
            PeregrineVoice *active = target;
            if (!active || active.phase != PhaseAuthorizing) return;
            if (granted) requestSpeech(active);
            else active.phase = PhaseDenied;
        });
    }];
}

void peregrine_voice_start(void *handle) {
    PeregrineVoice *voice = (__bridge PeregrineVoice *)handle;
    if (peregrine_voice_access() != AccessReady) {
        voice.phase = PhaseDenied;
        return;
    }
    SFSpeechRecognizer *recognizer = systemRecognizer();
    if (!recognizer.supportsOnDeviceRecognition || !recognizer.isAvailable) {
        [voice fail];
        return;
    }
    @try {
        AVAudioEngine *engine = [[AVAudioEngine alloc] init];
        AVAudioInputNode *input = engine.inputNode;
        AVAudioFormat *format = [input outputFormatForBus:0];
        if (format.sampleRate <= 0 || format.channelCount == 0) {
            [voice fail];
            return;
        }
        SFSpeechAudioBufferRecognitionRequest *request = [[SFSpeechAudioBufferRecognitionRequest alloc] init];
        request.requiresOnDeviceRecognition = YES;
        request.shouldReportPartialResults = NO;
        request.taskHint = SFSpeechRecognitionTaskHintDictation;
        if (@available(macOS 13.0, *)) request.addsPunctuation = YES;
        voice.engine = engine;
        voice.request = request;
        voice.recognizer = recognizer;
        voice.phase = PhaseRecording;
        recognizer.queue = NSOperationQueue.mainQueue;
        __weak PeregrineVoice *target = voice;
        voice.task = [recognizer recognitionTaskWithRequest:request resultHandler:^(SFSpeechRecognitionResult *result, NSError *error) {
            PeregrineVoice *active = target;
            if (!active || (active.phase != PhaseRecording && active.phase != PhaseFinishing)) return;
            if (result.isFinal) {
                active.transcript = [result.bestTranscription.formattedString stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet];
                active.hasFinal = YES;
                [active stopInput];
                if (active.transcript.length == 0) [active fail];
                else if (active.phase == PhaseFinishing) active.phase = PhaseComplete;
            } else if (error && !active.hasFinal) {
                [active fail];
            }
        }];
        [input installTapOnBus:0 bufferSize:1024 format:format block:^(AVAudioPCMBuffer *buffer, AVAudioTime *time) {
            [request appendAudioPCMBuffer:buffer];
        }];
        voice.hasTap = YES;
        [engine prepare];
        if (![engine startAndReturnError:NULL]) [voice fail];
    } @catch (NSException *exception) {
        [voice fail];
    }
}

void peregrine_voice_finish(void *handle) {
    PeregrineVoice *voice = (__bridge PeregrineVoice *)handle;
    if (voice.phase != PhaseRecording) return;
    voice.phase = PhaseFinishing;
    [voice stopInput];
    if (voice.hasFinal) voice.phase = PhaseComplete;
    else [voice.request endAudio];
}

int peregrine_voice_phase(void *handle) {
    PeregrineVoice *voice = (__bridge PeregrineVoice *)handle;
    return voice.phase;
}

const char *peregrine_voice_transcript(void *handle) {
    PeregrineVoice *voice = (__bridge PeregrineVoice *)handle;
    return voice.phase == PhaseComplete ? voice.transcript.UTF8String : NULL;
}

void peregrine_voice_settings(void) {
    NSURL *url = [NSURL URLWithString:@"x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"];
    [NSWorkspace.sharedWorkspace openURL:url];
}
