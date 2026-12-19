# rmx 实现架构

系统设计见 [DESIGN.md](DESIGN.md)。本文描述代码如何组织。

## 术语

| 术语 | 含义 | 代码 |
|---|---|---|
| session | 被持久化的 PTY 及其进程（DESIGN.md 中的"窗口"） | `Session`、`SessionAddr` |
| group | 同名 session 的集合 | `Control` 的第一层键 |
| 连接 | 交给 session 的一条连接；attach 之后才是 client | `ConnId` |
| popup | 临时借用 tty 的程序 | `popup.rs` |

## Crate

```
src/          rmx（唯一的二进制）：CLI、attach 循环、popup 宿主、`rmx daemon`
rmx-proto/    包与编解码，见 PROTOCOL.md。no_std，无 IO
rmx-core/     协议三方的状态机，不做 IO：Control、Session、Client；Conn；定义 Vt trait；分辨终端发来的按键与报告
rmx-vt/       libghostty-vt 的薄封装，实现 Vt trait：feed、resize、快照、history
rmx-daemon/   控制线程、session 线程、PTY；由 `rmx daemon` 进入。平台差异全在 `src/sys/`
xtask/        cargo xtask：ci、doctor
```

依赖只能由外向内：`rmx` → `rmx-daemon` → `rmx-vt` → libghostty；`rmx`/`rmx-daemon`/`rmx-vt` → `rmx-core` → `rmx-proto`。`rmx-core` 不知道 mio 与 FFI 的存在；libghostty 的 API 变动只影响 `rmx-vt`。

只有一个二进制：client 拉起的 daemon 必然与自己同版本。

## 分层：sans-IO

`rmx-core` 里是协议三方的状态机：控制线程的 `Control`、session 的 `Session`、client 的 `Client`。它们不碰 socket、PTY 和终端，形状一致：

- **`process(packet)` 是对端包的唯一入口**，内部解码、分派。
- **其余方法是本方主动发生的事件**：PTY 有输出、积压写完了、用户要切换。
- **返回值就是全部结果**：`Outcome { send, then }`。`send` 是已经编码好的、要发给对端的包；`then` 是调用方接下来要做的那一件事。
- **状态机从不等待调用方**：没有回调，也没有要调用方实现的 trait（`Vt` 除外，它是计算，不是 IO）。需要调用方去做的事一律是返回的决定，做完的结果作为下一个事件回来。

```rust
impl Control {
    fn process<'a>(&'a mut self, packet: &'a [u8]) -> Outcome<'a>;
    fn answer(&mut self, packet: &[u8]) -> Vec<u8>;                // session 转来的问题
    fn used(&mut self, addr: SessionAddr);                         // 有连接成了 client
    fn exited(&mut self, addr: SessionAddr);
}   // Step::{Next, Open { addr, name, start: Option<Start> }, Close}

impl<V: Vt> Session<V> {
    fn process(&mut self, id: ConnId, packet: &[u8]) -> Outcome;
    fn join(&mut self, name: &str) -> (ConnId, Vec<u8>);           // 接收一条连接；Opened
    fn answered(&mut self, id: ConnId);                            // 控制线程的回答到了
    fn leave(&mut self, id: ConnId) -> Option<Size>;               // 连接断了；leader 交接导致的 resize
    fn output(&mut self, bytes: &[u8]) -> Vec<u8>;                 // 喂 VT；给每个 is_live 连接的包
    fn flushed(&mut self, id: ConnId, backlog: usize) -> Outcome;  // 积压过多则 lagging，清空则补快照
    fn input(&self) -> &[u8];  fn wrote(&mut self, n: usize);      // 发往 PTY 的输入
    fn exited(&self, exit: Exit) -> Vec<u8>;
}   // Outcome 另有 resize；Step::{Next, Input, Joined, Kill, Tell { conn, send }, Ask, Wait, Leave, Close}

impl Client {
    fn process<'a>(&mut self, packet: &'a [u8]) -> Outcome<'a>;
    fn open(&mut self, place: Place, dir: &str) -> Vec<u8>;
    fn step(&mut self, to: Move) -> Vec<u8>;                       // 相邻的 session 或组，或新建
    fn input(&mut self, bytes: &[u8]) -> Vec<u8>;
    fn resize / pause / resume -> Vec<u8>;
}   // Step::{Next, Show(bytes), Opened, Exited, Failed, Invalid}
```

IO 层的读循环因此都是同一个样子：`conn.raw()` 取一个包，交给 `process`，执行 `then`，`skip`，把 `send` 排进 `Conn`。`Step::Wait` 与 `Step::Leave` 不 `skip`：包留在原处，等回答到了再读，或随连接交还控制线程。

`Control` 只按地址记账，不持有 session 线程的句柄：句柄由 daemon 按地址自己存放。启动不是 `process` 中途等待的结果，而是它返回的决定：要启动的 session 在同一次调用里就已加入注册表，`Step::Open` 带上 `start`，daemon 先启动线程、存下句柄，再交出连接。下一个 `Open` 因此一定能找到它，查找与启动仍是一步。启动失败与其他结束没有区别：线程起不来时 daemon 回 `Error(Spawn)`，`Exited` 照常到来，`exited` 把它从注册表里去掉。group 不单独存储：它就是带同一组名的 session 集合，新 ID 是组内最大 ID 加一。

`Client` 在等 `Sessions` 期间先攒住用户敲的字节，知道去哪之后跟在 `Open` 后面发出；新建与 popup 选中的切换不需要等，`Open` 之后的 `Input` 本来就会被 daemon 交给新 session。等待期间 client 照常读键盘与信号，只有 popup 会阻塞它。前缀键（`src/prefix.rs`）留在二进制里：`Client` 只知道"切到下一个 session"，不知道是哪个键。终端发来的字节哪些是按键、哪些是终端自己发的报告，由 `rmx_core::terminal` 分辨，前缀键与 session 的 leader 规则共用它。

`Conn<S>` 是字节流上的包：两段缓冲，`fill` 读一次、`flush` 写到空或 `WouldBlock`，`raw`/`skip` 取包，`send`/`send_raw` 排包。状态机不认识它。

**连接的归属**：一条连接要么在控制线程的表里（没有当前 session），要么在某一个 session 线程的表里，没有第三种状态。两个线程的包分别交给 `Control::process` 与 `Session::process`：

| 包 | 连接在控制线程 | 连接在 session 线程 |
|---|---|---|
| `Open` | 在注册表里找到或启动 session，把连接交给它；失败则回 `Error` | 让连接离开本 session，连同未消费的 `Open` 还给控制线程 |
| `List`、`Rename` | 直接回答 | 把包的字节转给控制线程，暂停读这条连接；收到回答的字节后写回连接，继续读。连接不动 |
| `Resume` `Pause` `Input` `Resize` `Kill` | 丢弃 | 就地处理 |
| `History` | 回 `Error(NoSession)` | 就地回答：`Vt::history` 一次取出，切成 `Text`，最后 `Ok`。连接不因此成为 client |
| `Switch` | 回 `Error(NoSession)` | 就地处理：给 leader 的连接写一个 `Go`（`Step::Tell`），回 `Ok`；没有 client 则回 `Error(NoClient)` |

session 线程回 `Opened`，然后读连接缓冲里已经跟在 `Open` 后面的包。session 结束时，它给名下的连接发 `Exited`，再把它们放进 `Event::Exited` 一起还给控制线程：控制线程先把 session 从注册表里去掉，再接收连接，所以这些连接接下来的 `Open(Last)` 不会再找到它。

切换总由 client 自己发 `Open`，daemon 从不替 client 换 session：
- session 结束后，`Client` 收到 `Exited` 就发 `Open(Last group)`，落到组内上次用过的 session；组已经空了，回答是 `Error(NoGroup)`，这时才以 `Step::Exited` 结束。"组内还有没有"由控制线程在同一步里判断，不先 `List` 再决定。
- session 里的 `rmx attach X` 不嵌套：它在自己的连接上 `Open` 当前 session（`$RMX_SESSION`），再发 `Switch(X)`；session 线程把 `Go(X)` 写给 leader，leader 的 `Client` 像 popup 选中一样 `Open(X)`。敲下这条命令的终端就是 leader，所以动的正是它。X 不在时，leader 去而复返，见下一条。
- 切换失败（目标不存在，或起不来）时，`Client` 回到原来的 session，不显示任何东西：popup、`h`/`l`、`Go` 走的都是这一条。原来的 session 也不在了，才以 `Step::Failed` 结束。失败该怎么收场记在 `Client` 里（回去、结束、或以那次退出结束），每次 `Open` 的回答按顺序到达，所以只看最后一次。

线程间的消息因此只有：控制 → session 的 `Command::{Open, Answer}`，session → 控制的 `Event::{Returned, Ask, Used, Exited}`。热路径（`Input`、`Output`）不产生任何一条。控制线程回答转来的问题用 `Control::answer`，它只认 `List`、`Rename`。

控制线程从不等 session，也不保存 session 线程里的状态：session 只在事情发生时通知它（`Used`、`Exited`），通知与转来的问题走同一条通道，按发生的顺序到达。"使用"指一条连接成为 client（`Step::Joined`），而不是 `Open`：只为查看或结束一个 session 而打开它，不改变 `rmx attach <group>` 会去哪里。

**慢 client**：积压超过 4 MiB 的 client 进入 lagging，不再收到输出；积压清空后补一份快照。与 Pause 之后再 Resume 是同一个机制，所以缓冲有界，而慢的 client 既不拖慢 PTY，也不会被断开。

## 线程与事件循环

不使用 tokio。每个长期运行的线程拥有一个 mio `Poll`。

| 组件 | 模型 | 关注的事件源 |
|---|---|---|
| session 线程 ×N | mio 循环 | 启动时 openpty + spawn；之后 master、子进程的退出通知（Linux 上是 pidfd，macOS 上是 kqueue；均为 `SourceFd`）、client 连接、`Waker` |
| 控制线程 | mio 循环 | `rmx.sock`、不属于任何 session 的连接、`Waker`、SIGTERM/SIGINT（`signal-hook-mio`） |
| client | 单线程 mio 循环 | stdin、socket、信号（`signal-hook-mio`）；stdout 阻塞写；只在 popup 期间阻塞 |
| CLI 命令 | 阻塞 | 一次写出、读一个回复，然后自己关闭连接（`kill` 是 `Open` 加 `Kill`；`send` 是 `Open` 加 `Input`；`history` 是 `Open` 加 `History`，读到 `Ok` 为止） |

线程间通信：每个线程有一个 `Mailbox`，即 `std::sync::mpsc` 通道加上它 `Poll` 的 `mio::Waker`，`post` 先发送再唤醒；`UnixStream` 随消息 move。

mio 循环的规则：

- **边沿触发**：可读时读到 `WouldBlock` 为止。
- **积极写**：有数据先直接 write，余下的进入缓冲，等 writable 事件。
- **公平预算**：每轮每个源最多读 64 KiB；未读完则记标记，以 0 超时进入下一轮。

## daemon 启动

1. 创建类命令（attach 到组或新建 session）连接 `rmx.sock`，得到 `ENOENT` 或 `ECONNREFUSED`；其他命令此时直接报告"无 session"。
2. client 运行 `current_exe() daemon --detach` 并等它退出。stdin 为 `/dev/null`，stderr 追加到 `$XDG_STATE_HOME/rmx/daemon.log`，stdout 是一条管道的写端。
3. `daemon --detach` 只做一件事：spawn `current_exe() daemon`，然后退出。真正的 daemon 因此不是任何人的子进程，不需要谁来 wait，全程没有 fork 之后运行的 Rust 代码。
4. daemon 在创建任何线程前：`setsid` → `chdir /` → `flock(rmx.lock)`（失败即静默退出）→ 删除残留的 socket 文件 → bind/listen → 把 stdout 换成 `/dev/null`。
5. client 阻塞读管道直到 EOF：daemon 已在监听，或已退出（启动失败，或在竞争中落败）。之后连接，短暂重试。

没有 session 也没有连接的 daemon 等 5 秒后退出；最后一个 session 结束时立即退出，先删除 socket 文件。

## 用类型保证 invariants

| Invariant（DESIGN.md） | 保证方式 |
|---|---|
| 单一所有者，VT 不加锁 | libghostty 的 `Terminal` 为 `!Send`：由 session 线程自己创建，跨线程只传字节与 fd；代码中没有 `Arc<Mutex<_>>` |
| 连接只有一个所有者 | `UnixStream` 被 move 进 channel，原线程在类型上无法再使用 |
| fd 全部 CLOEXEC | fd 由 std、mio、rustix 创建，全部带 CLOEXEC；全程使用 `OwnedFd`/`BorrowedFd`。唯一的例外是 popup 继承的结果管道。macOS 不能在创建时原子地设置 CLOEXEC，别的线程恰在此时 fork 出的子进程会带上它，所以那里的子进程在 exec 前自己把 stderr 之后的 fd 都标上 CLOEXEC |
| 缓冲有界 | 包长上限 1 MiB；client 的积压超过上限即 lagging；PTY 输入超过上限即丢弃 |
| ID 不可变 | `SessionAddr` 的字段没有任何修改路径；显示名另存于 `Entry::name` |
| 字节不改写 | 测试：任意字节流经过 rmx 后逐字节一致 |
| master 永远被读 | 测试：无 client 时持续输出的程序不阻塞 |

## unsafe 与 fd

- FFI 的 `unsafe` 留在上游 `libghostty-vt` 内；`rmx-proto`、`rmx-core`、`rmx-vt` 均 `#![forbid(unsafe_code)]`。
- 子进程用 `std::process::Command` 创建；CLOEXEC 与信号复位交给 std。`pre_exec` 只做 `setsid` 与 `TIOCSCTTY`，在 macOS 上另外给继承来的 fd 标 CLOEXEC，都是系统调用。
- `unsafe` 只在 `rmx-daemon/src/sys/` 里，每处附 `// SAFETY:`：`pre_exec`，以及 macOS 上的 `kevent` 与 `proc_pidinfo`。`rmx-daemon` 其余部分 `#![deny(unsafe_code)]`。
- 按编号继承的 fd（popup 的 `RMX_RESULT_FD`）通过 `/dev/fd/N` 重新打开，而不是 `from_raw_fd`。
- 系统调用用 `rustix`（遵循 I/O safety）。

## 错误与 panic

- 库用 `thiserror`（`rmx-proto`）或直接返回 `io::Result`（`rmx-daemon`）；`anyhow` 只在二进制里。
- 外部输入（client、PTY）不得触发 panic：解码失败是 `DecodeError`，client 侧的协议错误以 detach 处理。
- session 线程无论如何结束（包括 panic），都由 `Ended` 的 `Drop` 通知控制线程，其他 session 不受影响。

## 依赖

`mio`、`rustix`、`signal-hook` + `signal-hook-mio`、`libghostty-vt`、`thiserror`；二进制另有 `anyhow`。

支持 Linux 与 macOS，不支持 Windows。两者的差别都在 `rmx-daemon/src/sys/` 的 `linux.rs` 与 `macos.rs` 里，接口相同：打开 PTY 的 master、得知子进程退出（pidfd / kqueue 的 `EVFILT_PROC`）、读一个进程的工作目录（`/proc` / `proc_pidinfo`）、exec 前子进程要做的事。其他代码看不到平台差异。macOS 上另依赖 `libc`。

## 测试

仓库里目前没有测试。值得先写的：

| 类型 | 对象 |
|---|---|
| 单元 | `rmx-core`：三个状态机，喂包、看 `Outcome`；`src/prefix.rs`：前缀键；`rmx-proto`：编解码往返 |
| 往返 | VT 快照：序列化后喂给第二个终端，再次快照，结果一致 |
| 集成 | 临时 `XDG_RUNTIME_DIR` 下的真实 daemon 与 PTY：attach、切换、popup、kill |

CI：`cargo xtask ci`（fmt、`clippy -D warnings`、test），GitHub Actions 在 Linux 与 macOS 上各跑一遍（`.github/workflows/ci.yml`）。推送 `v*` tag 即发布（`release.yml`）：按 `CHANGELOG.md` 中该版本的一节建 release，附上 Linux（musl，静态）与 macOS 的 x86_64、aarch64 二进制。带后缀的 tag（如 `v0.1.0-rc.1`）是给人试用的预发布，可以没有 changelog 条目。

## v1 范围

- **实现**：单 daemon、group、前缀键（`d` `c` `h` `l` `j` `k` `s`）、快照恢复（含 scrollback）、popup（单向通道）、`attach`/`ls`/`kill`/`rename`/`history`；session 结束后落到组内的另一个 session，session 与 popup 里的 `attach` 切换终端。
- **暂不实现**：热升级与状态导出/导入、fd store、systemd socket activation、`events` 流、`--wait`、popup 回复通道、前缀键配置、macOS、模糊测试与基准。
- **已知不足**：被拆在两次 read 之间的 kitty 前缀序列不会被识别。
