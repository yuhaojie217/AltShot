![AltShot · 截下画面，也留住动作。](docs/guide-cover.png)

# AltShot

轻量的 Windows 截图和录屏工具。按下快捷键，框选屏幕上的一块区域，松开鼠标就能截图、开始录屏或提取文字。

**[下载 Windows x64 预览版](https://github.com/yuhaojie217/AltShot/releases/download/qa9.1/AltShot-QA9.1-Windows-x64.zip)**　·　[2 分 03 秒中文讲解（MP4）](https://github.com/yuhaojie217/AltShot/releases/download/qa9.1/AltShot-QA9.1-Guide.mp4)　·　[版本说明](https://github.com/yuhaojie217/AltShot/releases/tag/qa9.1)

## 连续框选，多张对照

按 **Alt + 1**，再按住 **Shift**。依次框出几张图，每次只松开鼠标左键。选错时按 Backspace 撤销上一块，按 Esc 可以取消整批。松开 Shift 后，贴图自动排在屏幕右侧，最后一张也会复制到剪贴板。

![按住 Shift 连选，撤销一次后松手排版](docs/multiple.gif)

| 鼠标或按键 | 对当前图片的操作 |
| --- | --- |
| 拖动图片 / 滚轮 | 移动 / 围绕指针缩放 |
| 拖动边角 | 等比例调节大小 |
| Ctrl + 滚轮 | 调整不透明度 |
| 拖动顶部圆点 | 自由旋转，按住 Shift 时以 15° 为一步 |
| 双击顶部圆点 / 双击边角 | 清除旋转 / 恢复原始大小 |
| Ctrl + 0 | 同时复原大小、角度和透明度 |
| Ctrl + C / Ctrl + S | 重新复制 / 保存 |
| 双击图片 | 关闭当前贴图 |

## 把一段动作贴在桌面上

跟着教程练操作时，可以把最想反复看的几秒录下来。按 **Alt + 3** 框选，录完点「停止保存」，再点「贴到桌面」。视频会置顶、静音循环播放，关掉贴图也会保留原文件。

![从区域录制到桌面循环播放的动画演示](docs/recording.gif)

拖动小窗移动位置，滚轮缩放，单击暂停或继续，右键关闭。错过通知，可以从托盘菜单贴上本次运行中最近一次成功保存的录屏。

录之前，可在托盘右键菜单里开关「录制系统声音」。它决定录屏文件里是否包含系统声音。桌面小窗始终静音，关闭小窗不会修改文件。

**[下载完整中文讲解](https://github.com/yuhaojie217/AltShot/releases/download/qa9.1/AltShot-QA9.1-Guide.mp4)**　00:00 连续贴图 · 00:22 单张调整 · 00:44 局部录屏 · 01:08 视频贴图 · 01:25 长截图 · 01:35 识字与翻译 · 01:46 剪贴板与设置

> 演示采用模拟的 Windows 11 桌面、程序界面素材和动画示例。为方便观看，部分操作已放大，首页动图已加速。

## 第一次使用

解压下载的 ZIP，双击 `altshot-qa9.1.exe`。从系统托盘右键打开设置，可以换快捷键、改保存目录或开启系统声音录制。已有旧版请先从托盘退出，版本间共用设置。

| 默认按键 | 用途 |
| --- | --- |
| Alt + 1 | 区域截图，保存并复制 |
| Alt + 2 | 长截图，空格切换自动滚动，Esc 完成 |
| Alt + 3 | 区域录屏，再按一次或按 Esc 停止保存 |
| Alt + 4 | 识别选区文字，复制到剪贴板 |
| Alt + 5 | 截图翻译，可分别复制原文和译文 |
| Alt + F | 贴出剪贴板中的图片或文字 |
| Alt + S | 快速保存剪贴板图片 |

录制时可以暂停和继续。要丢弃整次录制，点「放弃」后在 4 秒内再次确认。等待保存完成后再开始下一次录制。

## 按需安装

普通截图和图片贴图可直接使用。以下组件不随安装包分发。

- **录屏和视频贴图**需要 [FFmpeg](https://ffmpeg.org/download.html) 的 Windows 版本，包含 gdigrab、libx264 和 AAC。将可信来源的 `ffmpeg.exe` 放在 AltShot 旁边，或加入 PATH。
- **文字识别**使用 Windows OCR。请安装对应语言的识别组件。
- **截图翻译**需要 [Ollama](https://ollama.com/) 和翻译模型。识别出的文字会发送给本机 Ollama 服务。需要离线使用时请选择已下载的本地模型。可在设置里更换模型，默认模型下载命令如下。

```powershell
ollama pull s2021008840/hy-mt2:1.8b-q4_k_m
```

![翻译窗口示例](docs/translate.png)

<details>
<summary>查看快捷键设置</summary>

![设置窗口](docs/settings.png)

</details>

## 从源码构建

在 Windows x64 上使用 Rust 1.100.1 的 GNU 工具链验证。安装 Rust 和对应链接工具后，在项目根目录运行以下命令。

```powershell
cargo test --locked
cargo build --locked --release
```

生成文件位于 `target/release/altshot.exe`。第三方依赖说明见 [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt)。

QA9.1 是未签名的预览版。多屏缩放、快捷键冲突和系统声音录制仍需更多设备验证。反馈时请附上 Windows 版本、屏幕缩放比例和操作步骤，注意遮盖截图中的私人信息。
