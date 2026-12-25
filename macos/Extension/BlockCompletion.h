#import <FSKit/FSKit.h>

NS_ASSUME_NONNULL_BEGIN

@interface BlockCompletionVolume : FSVolume

- (void)completeIOForFile:(FSItem *)file
                   offset:(off_t)offset
                   length:(size_t)length
                   status:(NSError *)status
                    flags:(FSCompleteIOFlags)flags
              operationID:(FSOperationID)operationID
             replyHandler:(void (^)(FSCompleteIOResult * _Nullable, NSError * _Nullable))reply
    NS_SWIFT_NAME(completeIO(for:offset:length:status:flags:operationID:replyHandler:));

- (void)finishBlockIOForFile:(FSItem *)file
                     offset:(off_t)offset
                     length:(size_t)length
                 statusCode:(int32_t)statusCode
                      flags:(FSCompleteIOFlags)flags
                operationID:(FSOperationID)operationID
               replyHandler:(void (^)(FSCompleteIOResult * _Nullable, NSError * _Nullable))reply
    NS_SWIFT_NAME(finishBlockIO(for:offset:length:statusCode:flags:operationID:replyHandler:));

@end

NS_ASSUME_NONNULL_END
