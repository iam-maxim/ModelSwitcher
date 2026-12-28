#import <Foundation/Foundation.h>
#import <AppKit/AppKit.h>
#import <ServiceManagement/ServiceManagement.h>
#import <string.h>

// Bridge for the SMAppService login-item API (macOS 13+) and atomic
// LaunchAgent XML plist serialization via Foundation.
// Rust cannot catch Objective-C exceptions, so all calls are wrapped here
// and surface as plain integer error codes:
//   0            success
//   -12500       API unavailable (macOS < 13)
//   -12501       Objective-C exception caught
//   other        NSError.code from ServiceManagement / Foundation
//
// Version check uses NSAppKitVersionNumber instead of @available: the
// project's deployment target (macOS 11/13) keeps symbol resolution simple.

static void write_error_detail(NSError *error, char *err_buf, size_t err_cap) {
    if (err_buf == NULL || err_cap == 0) {
        return;
    }
    err_buf[0] = '\0';
    if (error == nil) {
        return;
    }
    NSString *domain = error.domain ?: @"unknown";
    NSString *desc = error.localizedDescription ?: @"";
    NSString *msg = [NSString stringWithFormat:@"[domain=%@ code=%ld] %@", domain, (long)error.code, desc];
    const char *utf8 = [msg UTF8String];
    if (utf8 == NULL) {
        return;
    }
    strlcpy(err_buf, utf8, err_cap);
}

static void write_cstr_detail(const char *msg, char *err_buf, size_t err_cap) {
    if (err_buf == NULL || err_cap == 0) {
        return;
    }
    if (msg == NULL) {
        err_buf[0] = '\0';
        return;
    }
    strlcpy(err_buf, msg, err_cap);
}

int smapp_main_status(void) {
    @autoreleasepool {
        @try {
            if (NSAppKitVersionNumber < 2299) return -12500; // macOS 13 (Ventura) = 2299
            return (int)[SMAppService.mainAppService status];
        } @catch (NSException *exception) {
            (void)exception;
            return -12501;
        }
    }
}

int smapp_main_register_detail(char *err_buf, size_t err_cap) {
    @autoreleasepool {
        write_cstr_detail("", err_buf, err_cap);
        @try {
            if (NSAppKitVersionNumber < 2299) {
                write_cstr_detail("SMAppService requires macOS 13 or later", err_buf, err_cap);
                return -12500;
            }
            NSError *error = nil;
            if ([SMAppService.mainAppService registerAndReturnError:&error]) return 0;
            write_error_detail(error, err_buf, err_cap);
            return error ? (int)error.code : -1;
        } @catch (NSException *exception) {
            NSString *reason = exception.reason ?: exception.name ?: @"NSException";
            write_cstr_detail([reason UTF8String], err_buf, err_cap);
            return -12501;
        }
    }
}

int smapp_main_unregister_detail(char *err_buf, size_t err_cap) {
    @autoreleasepool {
        write_cstr_detail("", err_buf, err_cap);
        @try {
            if (NSAppKitVersionNumber < 2299) {
                write_cstr_detail("SMAppService requires macOS 13 or later", err_buf, err_cap);
                return -12500;
            }
            NSError *error = nil;
            if ([SMAppService.mainAppService unregisterAndReturnError:&error]) return 0;
            write_error_detail(error, err_buf, err_cap);
            return error ? (int)error.code : -1;
        } @catch (NSException *exception) {
            NSString *reason = exception.reason ?: exception.name ?: @"NSException";
            write_cstr_detail([reason UTF8String], err_buf, err_cap);
            return -12501;
        }
    }
}

int smapp_write_launch_agent_plist(
    const char *plist_path,
    const char *label,
    const char *exe_path,
    char *err_buf,
    size_t err_cap
) {
    @autoreleasepool {
        write_cstr_detail("", err_buf, err_cap);
        if (plist_path == NULL || label == NULL || exe_path == NULL) {
            write_cstr_detail("null argument passed to smapp_write_launch_agent_plist", err_buf, err_cap);
            return -1;
        }
        @try {
            NSString *nsPath = [NSString stringWithUTF8String:plist_path];
            NSString *nsLabel = [NSString stringWithUTF8String:label];
            NSString *nsExe = [NSString stringWithUTF8String:exe_path];
            if (nsPath == nil || nsLabel == nil || nsExe == nil) {
                write_cstr_detail("invalid UTF-8 argument for LaunchAgent plist", err_buf, err_cap);
                return -1;
            }
            NSDictionary *dict = @{
                @"Label": nsLabel,
                @"ProgramArguments": @[nsExe],
                @"RunAtLoad": @YES,
                @"ProcessType": @"Interactive",
            };
            NSError *error = nil;
            NSData *xmlData = [NSPropertyListSerialization
                dataWithPropertyList:dict
                              format:NSPropertyListXMLFormat_v1_0
                             options:0
                               error:&error];
            if (xmlData == nil) {
                write_error_detail(error, err_buf, err_cap);
                return error ? (int)error.code : -1;
            }
            if (![xmlData writeToFile:nsPath options:NSDataWritingAtomic error:&error]) {
                write_error_detail(error, err_buf, err_cap);
                return error ? (int)error.code : -1;
            }
            return 0;
        } @catch (NSException *exception) {
            NSString *reason = exception.reason ?: exception.name ?: @"NSException";
            write_cstr_detail([reason UTF8String], err_buf, err_cap);
            return -12501;
        }
    }
}
