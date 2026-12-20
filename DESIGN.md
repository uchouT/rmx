# rmx 架构

## 设计哲学

- **直通，不重绘**：程序输出原样到达外层终端，rmx 不翻译、不合成。
- **只做持久化 + 组 + 切换**：分屏、布局、渲染交给终端 emulator 和窗口管理器。
- **不绑定终端 emulator**：前缀键在 client 内截获，任何终端、ssh 下都能用。
- **可组合**：选择器等 UI 是普通程序，只用公开接口：popup 就是 `$RMX_POPUP`，rmx 本身不带默认的选择器。
- **对被持久化的进程透明**：窗口里的程序只看到一个普通终端。

## 架构

```
外层终端 (kitty / sshd 的 PTY)
 └─ rmx client       stdin/stdout = 外层 PTY slave；1 条 session 连接 → rmx.sock，切换时先建后拆
     └─ popup        继承 tty + RMX_RESULT_FD（管道的写端）

rmxd（单进程，按需启动）
 ├─ 控制线程         rmx.sock、注册表（组 / 窗口）、目标解析、信号
 └─ 窗口线程 ×N      spawn 子进程；master、VT（libghostty-vt）、已 attach 的 client 连接
     └─ 子进程       fd 0/1/2 = PTY slave；独立 kernel session
```

| 状态 | 唯一所有者 |
|---|---|
| master、VT、client 连接、PTY 输入缓冲 | 窗口线程 |
| 注册表、监听 socket、control 连接 | 控制线程 |
| 外层 tty、前缀状态、当前窗口 | client |

线程间只传消息（队列 + mio `Waker`）。

**组**：只存在于控制线程内存中。每个窗口只属于一个组，组内顺序就是序号；组随第一个窗口出现、随最后一个窗口消失。

**生命周期**：只有创建类命令会启动 rmxd；最后一个窗口退出后 rmxd 退出。`flock(rmx.lock)` 保证唯一实例。

```
$XDG_RUNTIME_DIR/        用户私有，0700，由 logind 创建
  rmx.lock               rmxd 在整个生命周期内持有
  rmx.sock               唯一入口
```

没有 `XDG_RUNTIME_DIR` 时退回 `/tmp/rmx-$UID/`：自建 0700 目录并校验属主，文件名不变。

## 数据链路

```
输入    外层终端 → stdin → client(前缀状态机) ─[Input]→ 窗口线程 → master → 程序
输出    程序 → master → 窗口线程 ─┬─[Output]→ client → stdout → 外层终端
                                 └─ vt.feed()
尺寸    SIGWINCH → client ─[Resize]→ 窗口线程（仅 leader）→ TIOCSWINSZ + vt.resize
attach  connect(rmx.sock) → Attach(place, size, dir, env)
        → 控制线程找到或启动窗口 → 连接永久交给窗口线程 → Attached → 快照 → 实时流
切换    新连接 Attach(place) → Attached：改用新连接，关旧的；Error：关新连接，留在原处
        （h/l/j/k 先在新连接上 List 算出目标）。期间敲的键等切换落定再发
询问    List / Rename：控制线程直接回答
kill    Kill(addr) → 连接带着请求去窗口线程 → 挂断 → Ok → 连接回到控制线程
        → 窗口结束 → 它的 session 连接收到 Exited
send    Send(addr, bytes) → 同上，写进 PTY → Ok；不改变 leader
history History(addr) → 同上，窗口线程就地从 VT 取出 → Text… → Ok；窗口不算被使用
popup   [Pause] → 借出 tty → popup 里的 rmx attach 写 "switch <target>\n"
        → 退出 → 收回 tty → 切换，或 [Resume] → 快照
嵌套    session 里的 rmx attach：Switch($RMX_SESSION, target) → Ok；
        leader 收到 Go(target) → 切换
结束    Exited → 连接关闭 → 新连接 Attach(Last group) → 组内上次用过的窗口，或 Error → 退出
```

协议见 [PROTOCOL.md](PROTOCOL.md)：连接分两种。control 连接发带地址的请求，可以连着发，按序得到回答；`Attach` 成功后它永久成为一个窗口的 session 连接，只传终端的包、输出和事件。popup 结果通道为文本行。

## Invariants

**透明性**
1. master 永远被读：窗口线程持续读 master 并喂给 VT，与 client 无关。
2. 字节不改写：`Input`/`Output` 原样透传，VT 只旁观。
3. PTY 只受用户输入和 leader 尺寸影响；Pause、popup、client 进出都不改变它。
4. 画面只用快照恢复：attach、切换、popup 结束后一律由快照重建。

**并发**
5. 单一所有者：每份状态只有一个所有者线程，VT 不加锁。
6. 热路径（master → VT → client）不跨线程，不访问任何共享资源。
7. 每个连接任一时刻只有一个所有者线程。session 连接从 `Attach` 起属于它的窗口线程，直到关闭；control 连接只为回答一个关于某窗口的请求而去那里一趟，回答完就回到控制线程。窗口线程之间不传递连接。
8. 控制线程不等窗口线程：spawn 在控制线程里同步完成（不等子进程运行），其余请求要么当场回答，要么连同连接交出去。
9. 信号经 self-pipe 进入控制线程的事件循环，窗口线程不处理信号。

**资源**
10. 缓冲有界：慢 client 不拖慢 PTY 读取和其他 client；它跳过积压，追上后由快照补齐。
11. fd 全部 `CLOEXEC`；spawn 后关闭 slave；fork 到 exec 之间只做 async-signal-safe 操作。
12. 只有 rmxd 删除 socket 文件；只有创建类命令启动 rmxd。

**身份与兼容**
13. client 无状态：杀掉 client 等于 detach。一条连接 attach 的窗口只由它的 `Attach` 决定，此后不变。
14. ID 不可变、名字可变：环境变量、协议、日志只使用 ID。
15. 一个窗口 = 一个 PTY = 一个 kernel session；组不对应任何 kernel 对象。
16. 每个包都带协议版本；无法理解或不属于这种连接的包被回报，随后连接关闭。除此之外 daemon 只在发出 `Exited` 后关闭连接。
17. 找到或启动窗口是控制线程里的一步：同时打开同一个不存在的组，得到同一个窗口。

## Out of Scope

分屏与布局、服务端渲染、cgroup 集成。
