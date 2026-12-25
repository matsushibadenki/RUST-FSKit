#import "BlockCompletion.h"
#include <errno.h>

@implementation BlockCompletionVolume

- (void)completeIOForFile:(FSItem *)file
                   offset:(off_t)offset
                   length:(size_t)length
                   status:(NSError *)status
                    flags:(FSCompleteIOFlags)flags
              operationID:(FSOperationID)operationID
             replyHandler:(void (^)(FSCompleteIOResult *, NSError *))reply {
    // FSKit documents nil on success even though its Swift entry point imports
    // status as nonoptional. Normalize the Objective-C message before bridging.
    int32_t code = 0;
    if (status != nil) {
        NSInteger error = status.code;
        code = error != 0 && error >= INT32_MIN && error <= INT32_MAX ? (int32_t)error : EIO;
    }
    [self finishBlockIOForFile:file offset:offset length:length statusCode:code
                        flags:flags operationID:operationID replyHandler:reply];
}

- (void)finishBlockIOForFile:(FSItem *)file
                     offset:(off_t)offset
                     length:(size_t)length
                 statusCode:(int32_t)statusCode
                      flags:(FSCompleteIOFlags)flags
                operationID:(FSOperationID)operationID
               replyHandler:(void (^)(FSCompleteIOResult *, NSError *))reply {
    (void)file;
    (void)offset;
    (void)length;
    (void)statusCode;
    (void)flags;
    (void)operationID;
    reply(nil, [NSError errorWithDomain:NSPOSIXErrorDomain code:ENOTSUP userInfo:nil]);
}

@end
