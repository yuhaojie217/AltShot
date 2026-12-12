![AltShot · 截下画面，也留住动作。](docs/cover.png)

# AltShot

轻量的 Windows 截图和录屏工具。按下快捷键，框选屏幕上的一块区域，松开鼠标就能截图、开始录屏或提取文字。

**[下载 Windows x64 预览版](https://github.com/yuhaojie217/AltShot/releases/download/qa9.1/AltShot-QA9.1-Windows-x64.zip)**　·　[30 秒宣传片（MP4）](https://github.com/yuhaojie217/AltShot/releases/download/qa9.1/AltShot-QA9.1-Demo.mp4)　·　[版本说明](https://github.com/yuhaojie217/AltShot/releases/tag/qa9.1)

## 把一段动作贴在桌面上

跟着教程练操作时，可以把最想反复看的几秒录下来。按 **Alt + 3** 框选，录完点「停止保存」，再点「贴到桌面」。视频会置顶、静音循环播放，关掉贴图也会保留原文件。

![从区域录制到桌面循环播放的动画演示](docs/demo.gif)

拖动小窗移动位置，滚轮缩放，单击暂停或继续，右键关闭。错过通知，可以从托盘菜单贴上本次运行中最近一次成功保存的录屏。

> 视频和动图使用原版启动动画、程序界面素材与逐帧绘制的场景演示操作。实际布局会随屏幕缩放和选区变化。

## 第一次使用

解压下载的 ZIP，双击 `altshot-qa9.1.exe`。从系统托盘右键打开设置，可以换快捷键、改保存目录或开启系统声音录制。已有旧版请先从托盘退出，版本间共用设置。

| 默认按键 | 用途 |
| --- | --- |
| Alt + 1 | 区域截图，保存并复制 |
| Alt + 2 | 长截图，滚动页面后按 Esc 完成 |
| Alt + 3 | 区域录屏，再按一次或按 Esc 停止保存 |
| Alt + 4 | 识别选区文字，复制到剪贴板 |
| Alt + 5 | 截图翻译，可分别复制原文和译文 |
| Alt + F | 把剪贴板图片贴到屏幕上 |
| Alt + S | 快速保存剪贴板内容 |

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
