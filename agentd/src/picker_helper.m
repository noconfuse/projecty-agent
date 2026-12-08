// 系统原生选择框（macOS 助手）—— agentd 首次用到时用系统 clang 现编（picker.rs）。
//
// 为什么不用 osascript 的 `choose folder`：
// macOS 10.15+ 的打开/保存面板由系统服务进程上漆，**面板语言只认「弹窗进程在磁盘上的
// 真 bundle」**。osascript 是个裸命令行程序（本地化声明只在二进制内嵌段里，服务进程
// 枚举不到）⇒ 面板框架（Favorites / Recents / Search / Cancel / New Folder…）全英文，
// 只有 AppleScript 自己提供的「选取」按钮跟着系统是中文 —— 半边英半边中（2026-10-23 用户报）。
// 这个 helper 由 picker.rs 编成真正的最小 .app：磁盘上的 Contents/Info.plist 声明
// zh-Hans / zh-Hant（外加两个空 .lproj 目录保险）⇒ 面板跟随系统语言显示中文。
//
// 用法：
//   `dirpicker-helper --title=<标题> [默认目录]`        选目录（新建会话的工作目录）
//   `dirpicker-helper --file --title=<标题> [默认目录]` 选文件（技能 zip 包）
//   `dirpicker-helper --files --title=<标题> [默认目录]` 选多个文件（输入框「＋」添附件）
//   选中 ⇒ 绝对路径（UTF-8，一行一条）写 stdout，exit 0
//   取消 ⇒ 一个字都不输出，exit 3（picker.rs 的 run() 翻成「取消」）
//
// ⚠️ 标题由调用方传（`picker.rs` 里的 `DIR_TITLE` / `ZIP_TITLE`）—— 那句界面上的话在
//    整个项目里只有一个家，这里不抄第二份（抄了就会各自漂）。
#import <AppKit/AppKit.h>
#import <stdio.h>
#import <string.h>

int main(int argc, const char *argv[]) {
    @autoreleasepool {
        // AppKit 起输入法时会往 stderr 打一行无害日志（"+[IMKClient subclass]: chose …"）。
        // 不掐掉的话，用户点取消时 stderr 不空，picker.rs 会把「取消」误判成报错。
        // helper 没有任何需要往 stderr 说的话，全掐。
        freopen("/dev/null", "w", stderr);

        [NSApplication sharedApplication];
        // accessory：不进 Dock、没有菜单栏 —— 它就只是一个面板。
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        [NSApp finishLaunching];

        BOOL fileMode = NO;
        BOOL filesMode = NO;
        const char *defaultPath = NULL;
        const char *title = NULL;
        for (int i = 1; i < argc; i++) {
            if (strcmp(argv[i], "--file") == 0) {
                fileMode = YES;
            } else if (strcmp(argv[i], "--files") == 0) {
                filesMode = YES;
            } else if (strncmp(argv[i], "--title=", 8) == 0) {
                title = argv[i] + 8;
            } else if (argv[i][0] == '/') {
                defaultPath = argv[i];
            }
        }

        NSOpenPanel *panel = [NSOpenPanel openPanel];
        if (filesMode) {
            // 附件：什么文件都能收（图片、文档、压缩包…），一次可以选好几个。
            panel.canChooseFiles = YES;
            panel.canChooseDirectories = NO;
            panel.allowsMultipleSelection = YES;
            panel.canCreateDirectories = NO;
        } else if (fileMode) {
            // 技能包只收 zip —— 面板里别的文件直接灰掉，省得选错再报错。
            panel.canChooseFiles = YES;
            panel.canChooseDirectories = NO;
            panel.allowsMultipleSelection = NO;
            panel.canCreateDirectories = NO;
            panel.allowedFileTypes = @[ @"zip" ];
        } else {
            panel.canChooseFiles = NO;
            panel.canChooseDirectories = YES;
            panel.allowsMultipleSelection = NO;
            panel.canCreateDirectories = YES;
        }
        panel.prompt = @"选择";
        if (title != NULL) {
            panel.message = [NSString stringWithUTF8String:title];
        }
        // 默认目录只收绝对路径（picker.rs 那边也过滤过，这里再兜一道）。
        if (defaultPath != NULL) {
            panel.directoryURL = [NSURL fileURLWithPath:[NSString stringWithUTF8String:defaultPath]];
        }

        // agentd 是后台进程，不把面板顶到最前它会藏在别的窗口后面。
        // activateIgnoringOtherApps: 从 10.0 一直在，macOS 14 起名义上 deprecated，
        // 但新 API activate 不抢焦点（压不住别的 app），这里要的就是抢过来。
        [NSApp activateIgnoringOtherApps:YES];

        if ([panel runModal] == NSModalResponseOK) {
            // 单选 / 多选走同一个出口：`URLs` 单选时也就一条。
            for (NSURL *url in panel.URLs) {
                if (url != nil) {
                    printf("%s\n", url.fileSystemRepresentation);
                }
            }
            return 0;
        }
        return 3; // 取消
    }
}
