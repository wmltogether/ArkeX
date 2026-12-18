/*
New BSD License

Copyright (c) 2012 Google Inc. All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

   * Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.
   * Redistributions in binary form must reproduce the above
copyright notice, this list of conditions and the following disclaimer
in the documentation and/or other materials provided with the
distribution.
   * Neither the name of Ivan Krasin nor the names of its
contributors may be used to endorse or promote products derived from
this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.


Adapted from go-mtpfs PR #7, commit 19ba0d9, by James Hilliard.
ArkeX: optional catalog suppression, bounded waits, typed native errors and a separate adapter ABI.
*/
#import <Foundation/Foundation.h>
#import <ImageCaptureCore/ImageCaptureCore.h>

#include "image_capture.h"
#include <dlfcn.h>
#include <errno.h>
#include <stdatomic.h>

// Framework state stays on the main thread; blocking calls run on workers.
// Requests retain native state until completion, including after timeouts.
static const NSUInteger maxPayload = 16 * 1024 * 1024;
static const int commandTimeout = 30;
static const int openTimeout = 8;

@interface ArkeMtpReply : NSObject
@property(nonatomic, strong) dispatch_semaphore_t semaphore;
@property(nonatomic, strong) NSData *data;
@property(nonatomic, strong) NSData *response;
@property(nonatomic, copy) NSString *error;
@property(nonatomic) BOOL completed;
- (void)finish:(NSString *)error;
@end

@implementation ArkeMtpReply
- (instancetype)init {
    if ((self = [super init])) _semaphore = dispatch_semaphore_create(0);
    return self;
}
- (void)finish:(NSString *)error {
    if (self.completed) return;
    self.completed = YES;
    self.error = error;
    dispatch_semaphore_signal(self.semaphore);
}
@end

@interface ArkeMtpSession : NSObject <ICCameraDeviceDelegate> {
@public
    atomic_bool transportAlive;
}
@property(nonatomic, strong) ICCameraDevice *camera;
@property(nonatomic, strong) ArkeMtpReply *pending;
@property(nonatomic, strong) ArkeMtpReply *closeReply;
@property(nonatomic) uint32_t vendor;
@property(nonatomic) uint32_t product;
@property(nonatomic) uint32_t location;
@property(nonatomic) BOOL closed;
@property(nonatomic) BOOL opening;
@property(nonatomic, strong) NSMutableDictionary<NSNumber *, ICCameraFile *> *files;
- (ICCameraFile *)thumbnailFileForHandle:(uint32_t)handle;
- (void)invalidate:(NSString *)reason;
- (void)considerDevice:(ICDevice *)device;
@end

// Reuse the browser; replacing it can lose discovery callbacks.
@interface ArkeMtpBrowser : NSObject <ICDeviceBrowserDelegate>
@property(nonatomic, strong) ICDeviceBrowser *browser;
@property(nonatomic, strong) ArkeMtpSession *active;
- (void)open:(ArkeMtpSession *)session;
@end
static ArkeMtpBrowser *sharedBrowser;

@implementation ArkeMtpBrowser
- (void)open:(ArkeMtpSession *)session {
    if (self.active) {
        [session.pending finish:self.active.closed ?
            @"The previous ImageCaptureCore session is still closing; reconnect the phone" :
            @"An ImageCaptureCore connection is already active"];
        return;
    }
    self.active = session;
    if (!self.browser) {
        self.browser = [ICDeviceBrowser new];
        self.browser.delegate = self;
        self.browser.browsedDeviceTypeMask = (ICDeviceTypeMask)
            (ICDeviceTypeMaskCamera | ICDeviceLocationTypeMaskLocal);
        [self.browser start];
    } else {
        for (ICDevice *device in self.browser.devices) [session considerDevice:device];
    }
}
- (void)deviceBrowser:(ICDeviceBrowser *)browser didAddDevice:(ICDevice *)device
          moreComing:(BOOL)moreComing {
    [self.active considerDevice:device];
}
- (void)deviceBrowser:(ICDeviceBrowser *)browser didRemoveDevice:(ICDevice *)device
           moreGoing:(BOOL)moreGoing {
    if (device == self.active.camera)
        [self.active didRemoveDevice:device];
}
@end

@implementation ArkeMtpSession
- (instancetype)init {
    if ((self = [super init])) {
        atomic_init(&transportAlive, false);
        _closeReply = [ArkeMtpReply new];
        _files = [NSMutableDictionary new];
    }
    return self;
}
- (void)finishClose:(NSString *)error {
    // Delegates are non-retaining; clear them before releasing the session.
    if (self.camera.delegate == self) self.camera.delegate = nil;
    if (sharedBrowser.active == self) sharedBrowser.active = nil;
    [self.closeReply finish:error];
}
- (void)invalidate:(NSString *)reason {
    atomic_store_explicit(&transportAlive, false, memory_order_release);
    if (self.closed) return;
    self.closed = YES;
    [self.files removeAllObjects];
    [self.pending finish:reason];
    self.pending = nil;
    // Close our client session without disturbing the daemon's USB session.
    if (self.opening) return; // Late open completion must close before reuse.
    if (self.camera.hasOpenSession) {
        if (@available(macOS 10.15, *)) {
            [self.camera requestCloseSessionWithOptions:nil completion:^(NSError *error) {
                dispatch_async(dispatch_get_main_queue(), ^{ [self finishClose:error.localizedDescription]; });
            }];
        }
    } else {
        [self finishClose:nil];
    }
}
- (void)considerDevice:(ICDevice *)device {
    if (self.closed || self.camera || (uint32_t)device.usbVendorID != self.vendor ||
        (uint32_t)device.usbProductID != self.product || (uint32_t)device.usbLocationID != self.location ||
        ![device isKindOfClass:ICCameraDevice.class]) return;
    self.camera = (ICCameraDevice *)device;
    device.delegate = self;
    if (![device.capabilities containsObject:ICCameraDeviceCanAcceptPTPCommands]) {
        [self invalidate:@"The camera service does not support PTP commands for this device"];
        return;
    }
    if (@available(macOS 10.15, *)) {
        // This undocumented option suppresses our media catalog, which can delay PTP commands.
        // Resolve it at runtime so systems without the symbol retain ordinary session behavior.
        NSString * __unsafe_unretained *tethering =
            (NSString * __unsafe_unretained *)dlsym(RTLD_DEFAULT, "ICEnumerationPrioritizeTethering");
        NSDictionary *options = tethering && *tethering ? @{*tethering: @YES} : nil;
        self.opening = YES;
        [device requestOpenSessionWithOptions:options completion:^(NSError *error) {
            dispatch_async(dispatch_get_main_queue(), ^{
                self.opening = NO;
                if (self.closed) {
                    if (device.hasOpenSession) {
                        [device requestCloseSessionWithOptions:nil completion:^(NSError *closeError) {
                            dispatch_async(dispatch_get_main_queue(), ^{ [self finishClose:closeError.localizedDescription]; });
                        }];
                    } else {
                        [self finishClose:nil];
                    }
                    return;
                }
                atomic_store_explicit(&self->transportAlive, error == nil, memory_order_release);
                [self.pending finish:error.localizedDescription];
                self.pending = nil;
            });
        }];
    }
}
// Only reuse file objects delivered by this session; never start media enumeration for a thumbnail.
- (ICCameraFile *)thumbnailFileForHandle:(uint32_t)handle {
    return self.closed ? nil : self.files[@(handle)];
}
- (void)cameraDevice:(ICCameraDevice *)camera didAddItems:(NSArray<ICCameraItem *> *)items {
    if (self.closed || camera != self.camera) return;
    for (ICCameraItem *item in items) {
        if (item.ptpObjectHandle && [item isKindOfClass:ICCameraFile.class])
            self.files[@(item.ptpObjectHandle)] = (ICCameraFile *)item;
    }
}
- (void)cameraDevice:(ICCameraDevice *)camera didRemoveItems:(NSArray<ICCameraItem *> *)items {
    for (ICCameraItem *item in items) {
        if ([item isKindOfClass:ICCameraFolder.class]) { [self.files removeAllObjects]; return; }
        [self.files removeObjectForKey:@(item.ptpObjectHandle)];
    }
}
- (void)deviceDidBecomeReadyWithCompleteContentCatalog:(ICCameraDevice *)device {
    // Use incremental item callbacks; querying mediaFiles here can join another client's catalog work.
}
- (void)cameraDevice:(ICCameraDevice *)camera didReceiveThumbnail:(CGImageRef)thumbnail
            forItem:(ICCameraItem *)item error:(NSError *)error {}
- (void)cameraDevice:(ICCameraDevice *)camera didReceiveMetadata:(NSDictionary *)metadata
            forItem:(ICCameraItem *)item error:(NSError *)error {}
- (void)cameraDevice:(ICCameraDevice *)camera didRenameItems:(NSArray<ICCameraItem *> *)items {}
- (void)cameraDeviceDidChangeCapability:(ICCameraDevice *)camera {}
- (void)cameraDevice:(ICCameraDevice *)camera didReceivePTPEvent:(NSData *)eventData {}
- (void)cameraDeviceDidRemoveAccessRestriction:(ICDevice *)device {}
- (void)cameraDeviceDidEnableAccessRestriction:(ICDevice *)device {
    [self.files removeAllObjects];
}
- (void)device:(ICDevice *)device didOpenSessionWithError:(NSError *)error {
    // Handled by the open completion.
}
- (void)device:(ICDevice *)device didCloseSessionWithError:(NSError *)error {
    if (!self.closed) [self invalidate:error.localizedDescription ?: @"ImageCaptureCore session closed"];
}
- (void)didRemoveDevice:(ICDevice *)device {
    [self invalidate:@"Phone disconnected from ImageCaptureCore; reconnect the phone"];
    [self finishClose:nil];
}
@end

void *arkex_ic_open(uint32_t vendor, uint32_t product, uint32_t location, char **error) {
    @autoreleasepool {
        if (@available(macOS 10.15, *)) {
            if (NSThread.isMainThread) {
                *error = strdup("ImageCaptureCore must be opened from a worker thread");
                return NULL;
            }
            ArkeMtpSession *session = [ArkeMtpSession new];
            session.vendor = vendor; session.product = product; session.location = location;
            ArkeMtpReply *reply = [ArkeMtpReply new];
            dispatch_async(dispatch_get_main_queue(), ^{
                session.pending = reply;
                if (!sharedBrowser) sharedBrowser = [ArkeMtpBrowser new];
                [sharedBrowser open:session];
            });
            // Other clients' catalog work can still delay opening.
            if (dispatch_semaphore_wait(reply.semaphore,
                    dispatch_time(DISPATCH_TIME_NOW, (int64_t)openTimeout * NSEC_PER_SEC))) {
                *error = strdup("ImageCaptureCore session timed out; unlock and reconnect the phone");
                dispatch_async(dispatch_get_main_queue(), ^{ [session invalidate:@"Session open timed out"]; });
                return NULL;
            }
            if (reply.error) {
                *error = strdup(reply.error.UTF8String);
                dispatch_async(dispatch_get_main_queue(), ^{ [session invalidate:reply.error]; });
                return NULL;
            }
            return (__bridge_retained void *)session;
        }
        *error = strdup("ImageCaptureCore MTP forwarding requires macOS 10.15 or later");
        return NULL;
    }
}

static void *copyData(NSData *data) {
    if (!data.length) return NULL;
    void *copy = malloc(data.length);
    if (copy) memcpy(copy, data.bytes, data.length);
    return copy;
}

arkex_ic_reply arkex_ic_command(void *handle, const void *command, size_t commandSize,
                            const void *out, size_t outSize) {
    @autoreleasepool {
        arkex_ic_reply result = {0};
        if (NSThread.isMainThread || commandSize < 12 || commandSize > 32 || outSize > maxPayload) {
            result.error_code = EINVAL;
            result.error = strdup("Invalid ImageCaptureCore command or calling thread");
            return result;
        }
        ArkeMtpSession *session = (__bridge ArkeMtpSession *)handle;
        ArkeMtpReply *reply = [ArkeMtpReply new];
        // Copy before dispatch so no caller-owned memory escapes the blocking call.
        NSData *packet = [NSData dataWithBytes:command length:commandSize];
        NSData *payload = outSize ? [NSData dataWithBytes:out length:outSize] : nil;
        dispatch_async(dispatch_get_main_queue(), ^{
            if (session.closed || !session.camera.hasOpenSession) {
                [reply finish:@"ImageCaptureCore session is closed; reconnect the phone"];
                return;
            }
            session.pending = reply;
            void (^sendPTP)(void) = ^{
                if (reply.completed) return;
                if (session.closed) { [reply finish:@"ImageCaptureCore session is closed"]; return; }
                if (@available(macOS 10.15, *)) {
                    [session.camera requestSendPTPCommand:packet outData:payload
                        completion:^(NSData *data, NSData *response, NSError *error) {
                            dispatch_async(dispatch_get_main_queue(), ^{
                                if (reply.completed) return;
                                NSString *message = error.localizedDescription;
                                if (data.length > maxPayload || response.length > 32)
                                    message = @"ImageCaptureCore response exceeded the buffer limit";
                                if (!message) { reply.data = data; reply.response = response; }
                                [reply finish:message];
                                session.pending = nil;
                            });
                        }];
                }
            };
            uint16_t operation = 0;
            uint32_t objectHandle = 0;
            memcpy(&operation, (const uint8_t *)packet.bytes + 6, sizeof(operation));
            if (operation == 0x100a && packet.length == 16)
                memcpy(&objectHandle, (const uint8_t *)packet.bytes + 12, sizeof(objectHandle));
            ICCameraFile *file = objectHandle ? [session thumbnailFileForHandle:objectHandle] : nil;
            if (!file) { sendPTP(); return; }
            [file requestThumbnailDataWithOptions:nil completion:^(NSData *data, NSError *error) {
                dispatch_async(dispatch_get_main_queue(), ^{
                    if (reply.completed) return;
                    if (session.closed) { [reply finish:@"ImageCaptureCore session is closed"]; return; }
                    if (error || !data.length || data.length > maxPayload) { sendPTP(); return; }
                    // The protocol engine still receives the ordinary GetThumb data/OK framing.
                    uint32_t response[] = {12, 3 | ((uint32_t)0x2001 << 16), 0};
                    memcpy(&response[2], (const uint8_t *)packet.bytes + 8, 4);
                    reply.data = data;
                    reply.response = [NSData dataWithBytes:response length:sizeof(response)];
                    [reply finish:nil];
                    session.pending = nil;
                });
            }];
        });
        if (dispatch_semaphore_wait(reply.semaphore,
                dispatch_time(DISPATCH_TIME_NOW, (int64_t)commandTimeout * NSEC_PER_SEC))) {
            result.error_code = ETIMEDOUT;
            result.error = strdup("ImageCaptureCore command timed out; its outcome is unknown. Reconnect the phone before retrying");
            dispatch_async(dispatch_get_main_queue(), ^{ [session invalidate:@"Command timed out"]; });
            return result;
        }
        if (reply.error) { result.error_code = EIO; result.error = strdup(reply.error.UTF8String); return result; }
        result.data_size = reply.data.length;
        result.response_size = reply.response.length;
        result.data = copyData(reply.data);
        result.response = copyData(reply.response);
        if ((result.data_size && !result.data) || (result.response_size && !result.response)) {
            result.error_code = ENOMEM;
            result.error = strdup("Unable to allocate ImageCaptureCore response buffer");
        }
        return result;
    }
}

char *arkex_ic_close(void *handle) {
    @autoreleasepool {
        ArkeMtpSession *session = CFBridgingRelease(handle);
        if (NSThread.isMainThread) {
            [session invalidate:@"Session closed"];
            return NULL;
        }
        // Wait for close before allowing the camera to be reused.
        dispatch_async(dispatch_get_main_queue(), ^{ [session invalidate:@"Session closed"]; });
        if (dispatch_semaphore_wait(session.closeReply.semaphore,
                dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC)))
            return strdup("ImageCaptureCore session close timed out; reconnect the phone");
        return session.closeReply.error ? strdup(session.closeReply.error.UTF8String) : NULL;
    }
}

int arkex_ic_is_open(void *handle) {
    ArkeMtpSession *session = (__bridge ArkeMtpSession *)handle;
    return atomic_load_explicit(&session->transportAlive, memory_order_acquire);
}

static BOOL mainLoopStopped;
void arkex_ic_run_loop(void) {
    @autoreleasepool {
        mainLoopStopped = NO;
        // Keep CFRunLoop alive even before a browser has been created.
        NSPort *port = [NSMachPort port];
        [[NSRunLoop currentRunLoop] addPort:port forMode:NSDefaultRunLoopMode];
        while (!mainLoopStopped) {
            @autoreleasepool {
                [[NSRunLoop currentRunLoop] runMode:NSDefaultRunLoopMode
                    beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.1]];
            }
        }
        [port invalidate];
    }
}
void arkex_ic_stop_loop(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        mainLoopStopped = YES;
        CFRunLoopStop(CFRunLoopGetMain());
    });
}
