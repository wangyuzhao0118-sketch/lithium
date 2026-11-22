# prj22 · SSH Desk

用 Rust + GPUI 写的 macOS 原生 SSH 服务器管理器。布局仿 Claude / Codex 桌面端：左侧栏是服务器列表和功能导航，中间是主内容，右侧栏是常驻 SSH 终端。服务器上不需要安装任何东西。

## 运行

```bash
./bundle.sh                          # 编译并生成 target/SSH Desk.app
open "target/SSH Desk.app"
# 或开发时：cargo run -- [主机名] [--tab overview|processes|services|files]
```

## 工作方式

- **服务器列表**：读取 `~/.ssh/config` 里的 `Host` 条目（支持 Include），左下角「编辑 SSH 配置」可直接修改。
- **连接**：点击服务器后，右侧终端执行系统自带的 `ssh`，开启 ControlMaster 连接复用（`/tmp/sshdesk-*`）。密码、主机指纹确认都在终端里完成，之后后台的监控和管理命令都复用这条连接，不用再次认证。密钥 / ssh-agent 登录的服务器会直接连上。
- **概览**：CPU、内存、Swap、负载、网速、磁盘、运行时长（读取 `/proc`，仅支持 Linux），每 2 秒刷新；CPU、内存和上下行网速都有最近 2 分钟的走势图。
- **记住状态**：上次打开的服务器、功能页、侧栏开关、终端栏宽度保存在 `~/Library/Application Support/sshdesk/state`，下次启动自动恢复。
- **进程**：按 CPU / 内存 / PID / 名称排序，可按名称、命令行、用户或 PID 搜索，选中后可发送 TERM / KILL。
- **服务**：systemd 服务列表，可按全部 / 运行中 / 失败筛选，也可按名称或描述搜索；可以启动、停止、重启、设置开机自启，并查看最近日志。需要 root 或免密 sudo。
- **文件**：面包屑导航，双击进入文件夹；可按名称过滤、显示 / 隐藏点文件；可以新建文件夹、重命名（不会覆盖同名文件）、上传（scp）、下载到 ~/Downloads、删除；「编辑」和「在终端中打开」会在右侧终端里执行 `$EDITOR` 或 `cd`。

## 终端

- **多标签**：⌘T 新建、⌘W 关闭、⌘⇧[ / ⌘⇧] 或 Ctrl+Tab 切换。新标签复用已建立的 SSH 连接，不用重新登录；标签名显示远程 shell 设置的标题。
- **回看历史**：滚轮 / 触控板滚动，Shift+PageUp/PageDown，⌘↑/⌘↓ 翻页，Shift+Home/End 到顶/底。浏览历史时右侧会出现滚动条，底部有「回到底部」按钮。可保留 1 万行历史。
- **选择与复制**：拖动选择，双击选词，三击选行，Shift+点击扩展选区，⌘A 全选，⌘C 复制，⌘V 粘贴（支持 bracketed paste）。
- **鼠标模式**：vim（`set mouse=a`）、htop、tmux（`mouse on`）中的点击和滚轮会转发给程序；按住 Shift 可强制本地选择。
- **其他**：⌘+点击打开链接；⌘+ / ⌘- / ⌘0 调整字号；⌘K 清屏并清空历史；光标形状跟随程序设置，空闲时闪烁；会话结束后按 Enter 重新连接；拖动终端栏左边缘可调整宽度。

其他快捷键：⌘B 切换左侧栏，⌘J 切换终端栏，⌘R 刷新，⌘F 聚焦当前页的搜索框（Esc 清空，再按一次回到终端）。输入框支持中文输入法。

## 测试

`cargo test` 用 `tests/fixtures` 里的样例输出测试解析逻辑；`sshdesk --selftest 主机名` 对真实服务器跑一遍只读命令并打印解析结果。
