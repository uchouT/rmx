# rmx 协议

版本 2。用于 `rmx` 进程与 rmx daemon 之间，承载在 unix stream socket
`rmx.sock` 上。

本文只规定连接两端能观察到的行为，不规定实现。

## 术语

| 术语 | 含义 |
|---|---|
| daemon | 运行 session 的进程，每个用户一个 |
| client | 连接 daemon 的进程，如 `rmx attach`、`rmx kill` |
| session | 一个 PTY 和运行在上面的进程 |
| 地址 | session 的标识：组名加组内 id。id 在组内唯一，永不改变 |
| group | 带同一个组名的所有 session，除此之外什么也不是 |
| 显示名 | 只给人看的 session 名字，不参与标识 |
| control 连接 | 用来发请求的连接 |
| session 连接 | 作为某个 session 的终端的连接：接收它的输出，转发终端的输入 |
| attach | 把 control 连接变成 session 连接；之后连接就 attach 在那个 session 上 |
| leader | attach 在一个 session 上的连接中，PTY 跟随其终端尺寸的那一个 |
| 最近使用 | 一个组中最近被 attach 的 session |
| place | 找到一个 session 的方式，见 [Place](#place) |

## 模型

本节描述理解协议所需的状态。实现可以任意组织自己的数据，只要外部行为与本文
一致。

daemon 为每个 session 保存：

| 状态 | |
|---|---|
| 地址、显示名 | |
| 屏幕 | 当前画面与回滚，用于重画和 `History` |
| 工作目录 | session 中 shell 当前所在的目录 |
| session 连接 | attach 在它上面的连接，按 attach 的先后排列 |
| leader | 这些连接中的一个，没有连接时没有 |
| 最近 attach 的时刻 | 用于找出组中最近使用的 session |

连接有两种。每条连接都从 control 连接开始；`Attach` 成功后，它永久成为 session
连接：

| 种类 | 能发送的 | 收到的 |
|---|---|---|
| control 连接 | 请求 | 回答 |
| session 连接 | 终端的包 | 输出和事件 |

请求都在包里写明对象；回答只取决于请求本身，与连接之前发过什么无关。

session 连接或者**流动**，输出持续送达；或者**暂停**，输出不送达。

### Leader

PTY 的尺寸是 leader 终端的尺寸。

- session 没有 leader 时，attach 上来的连接成为 leader。
- 其他连接发来 `Input`，即用户在它的终端里按键、点击鼠标或粘贴，就成为
  leader。
- leader 离开时，attach 最久的连接成为 leader。

终端除了转发用户的操作，还会自己发出字节：对 session 中程序查询的应答、焦点
变化、鼠标移动、按键松开。这些是 `Report`。每个终端都会应答同一个查询，所以只
有 leader 的 `Report` 写入 PTY。

## 连接的状态

| 状态 | 事件 | 新状态 |
|---|---|---|
| control | `Attach` 成功 | session，流动 |
| control | `Attach` 失败 | control |
| session，流动 | `Pause` | session，暂停 |
| session，暂停 | `Resume` | session，流动 |
| session | `Exited` | 关闭 |
| 任意 | client 关闭连接 | 关闭；session 连接即 detach |

其余的包不改变状态。连接不会从 session 变回 control，也不会换到另一个
session。

## 编码

整数为小端序，没有填充。

| 类型 | 编码 |
|---|---|
| `u8` `u16` `u32` `i32` | 对应位数 |
| `string` | `u32` 字节数，然后是这么多字节的 UTF-8 |
| `bytes` | 包的剩余部分 |
| `address` | `string` 组名，`u32` id |
| `size` | `u16` 列，`u16` 行，`u16` 像素宽，`u16` 像素高 |
| `place` | `u8` 种类，然后是该种类的字段，见 [Place](#place) |
| `directory` | `u8` 种类，然后是该种类的字段，见 [Attach](#attach) |

每个包由头部和内容组成：

| 字段 | 类型 | |
|---|---|---|
| version | `u8` | 2 |
| type | `u8` | 见下面的表 |
| length | `u32` | 后面内容的字节数，至多 1048576 |

## 消息

control 连接上，client 发送请求，daemon 回答：

| 类型 | 请求 | 内容 | 回答 |
|---|---|---|---|
| 0x01 | [`List`](#list) | | `Sessions` |
| 0x02 | [`Rename`](#rename) | `address`，`string` 显示名 | `Ok` 或 `Error` |
| 0x03 | [`Kill`](#kill) | `address` | `Ok` 或 `Error` |
| 0x04 | [`Send`](#send) | `address`，`bytes` | `Ok` 或 `Error` |
| 0x05 | [`History`](#history) | `address`，`u8` 格式，`u32` 回滚行数 | 若干 `Text` 后跟 `Ok`，或 `Error` |
| 0x06 | [`Switch`](#switch) | `address`，`place` | `Ok` 或 `Error` |
| 0x07 | [`Attach`](#attach) | `place`，`size`，`directory`，`bytes` 环境 | `Attached` 或 `Error` |

| 类型 | 回答 | 内容 |
|---|---|---|
| 0x81 | [`Attached`](#attached) | `address`，`string` 显示名 |
| 0x82 | [`Sessions`](#sessions) | `u32` 个数，然后是这么多条记录 |
| 0x83 | [`Ok`](#ok) | |
| 0x84 | [`Error`](#error) | `u8` 错误码，`u32` 详情 |
| 0x85 | [`Text`](#text) | `bytes` |

session 连接上，client 发送终端的包，daemon 发送输出和事件。这些包都没有回答：

| 类型 | 终端的包 | 内容 |
|---|---|---|
| 0x10 | [`Input`](#input) | `bytes` |
| 0x11 | [`Report`](#report) | `bytes` |
| 0x12 | [`Resize`](#resize) | `size` |
| 0x13 | [`Pause`](#pause) | |
| 0x14 | [`Resume`](#resume) | `size` |

| 类型 | 输出和事件 | 内容 |
|---|---|---|
| 0x90 | [`Output`](#output) | `bytes` |
| 0xA0 | [`Exited`](#exited) | `u8` 种类，`i32` 值 |
| 0xA1 | [`Go`](#go) | `place` |

`Error` 也可能出现在 session 连接上，作为 daemon 关闭连接前的最后一个包，见
[错误](#错误)。

## 规则

1. **不必等待。** client 可以在 control 连接上连续发送请求，中间不读回答。
   `Attach` 例外：它必须是连接上的最后一个请求，client 在读到它的回答之前不
   再在这条连接上发送任何包。
2. **请求按序回答。** 每个请求按发送的顺序得到回答：`History` 由若干 `Text`
   和一个 `Ok` 回答，其余的由一个包回答。
3. **包只属于一种连接。** 请求只能在 control 连接上发送，终端的包只能在
   session 连接上发送。
4. **daemon 只在两种情况下关闭连接。** 收到不该收到或无法解析的包时，见
   [错误](#错误)；以及发出 `Exited` 之后。client 关闭连接即结束，session 连接
   也随之 detach。

## Place

place 说明如何找到一个 session，用于 `Attach`、`Switch` 和 `Go`。它是一个
`u8` 种类，然后是该种类的字段：

| 种类 | Place | 字段 | 找到的 session | 找不到时 |
|---|---|---|---|---|
| 0 | Session | `address` | 该地址的 session | 失败 |
| 1 | Last | `string` 组名 | 组中最近使用的；都没被 attach 过，则 id 最小的 | 失败 |
| 2 | Group | `string` 组名 | 同 Last | 启动一个 |
| 3 | New | `string` 组名 | 无，总是启动一个 | |

启动的 session 的 id 比组中最大的 id 大一，组中没有 session 时为 0。

找到组中的 session、找不到就启动一个，在 daemon 中是一步：两个连接同时 attach
同一个不存在的组，最终会 attach 在同一个 session 上。

## 请求

### List

查询所有 session。由 `Sessions` 回答。

### Rename

设置 `address` 处 session 的显示名，空名字清除显示名。

由 `Ok` 回答；没有这个 session 时由 `Error` `NoGroup` 或 `NoSession` 回答。

### Kill

像关闭终端窗口一样结束 `address` 处的 session：daemon 关闭 PTY，使上面的进程
收到挂断。

由 `Ok` 回答，此时挂断已经发出；没有这个 session 时由 `Error` `NoGroup` 或
`NoSession` 回答。进程退出后，attach 在这个 session 上的连接收到 `Exited`。

### Send

把字节原样写入 `address` 处 session 的 PTY，如同用户输入。不会附加任何字节，
包括换行。不影响谁是 leader。

由 `Ok` 回答，此时字节已交给 PTY；没有这个 session 时由 `Error` `NoGroup` 或
`NoSession` 回答。

### History

查询 `address` 处 session 显示的内容：先是回滚，然后是屏幕，作为文本。

| 字段 | 类型 | |
|---|---|---|
| 格式 | `u8` | 0 为纯文本；1 为带样式的文本，样式以转义序列表示 |
| 回滚行数 | `u32` | 屏幕之前至多多少行回滚；0 表示只要屏幕 |

屏幕是正在使用的那个：编辑器之类的程序占用备用屏幕时，就是备用屏幕。只因终端
太窄而折行的一行作为一行给出；屏幕底部的空行省略。样式只包括文字的样式，不设
置终端的任何状态，如模式、光标或标题。

文本取自同一时刻，在 daemon 收到 `History` 之后、发出第一个 `Text` 之前：无论
分成多少个 `Text`，都是 session 的同一幅画面。`History` 不算作使用。

由若干 `Text` 和一个 `Ok` 回答；没有这个 session 时由 `Error` `NoGroup` 或
`NoSession` 回答。

### Switch

请 `address` 处 session 的 leader 去 attach `place`：daemon 向 leader 发送
`Go`。session 中的程序用它让用户所在的终端换到别处，而不是在 session 里嵌套
一个 client。

由 `Ok` 回答，此时 `Go` 已经发出；leader 之后去了哪里不再报告。失败时由
`Error` 回答：`NoGroup` 或 `NoSession` 表示没有这个 session，`NoClient` 表示它
没有 session 连接。

### Attach

把这条连接变成 `place` 找到的 session 的 session 连接。

| 字段 | 类型 | |
|---|---|---|
| place | `place` | |
| 尺寸 | `size` | client 终端的尺寸；启动 session 时也是 PTY 的初始尺寸 |
| 目录 | `directory` | 启动 session 时，进程从哪里开始 |
| 环境 | `bytes` | `KEY=VALUE` 条目，各以一个 0 字节结尾；可以为空 |

目录是一个 `u8` 种类，然后是该种类的字段：

| 种类 | 目录 | 字段 | |
|---|---|---|---|
| 0 | Home | | 用户的主目录 |
| 1 | Path | `string` 路径 | 这个路径 |
| 2 | Of | `address` | 该地址的 session 的工作目录 |

目录和环境只在启动 session 时使用。路径不存在、或 Of 的 session 不存在时，进
程从用户的主目录开始。

启动的 session 运行用户的登录 shell，环境是 daemon 的环境加上 `Attach` 中的
条目，同名时以条目为准。

成功时，由 `Attached` 回答，连接成为 session 连接，处于流动状态：随后的
`Output` 先重画 session 的当前画面，再送达它新产生的输出。连接按
[Leader](#leader) 的规则参与尺寸的决定；session 记为最近使用。

失败时，由 `Error` 回答，连接仍是 control 连接。错误码为：place 找不到
session 时 `NoGroup` 或 `NoSession`；session 无法启动时 `Spawn`。

## 回答

### Attached

回答一个成功的 `Attach`：连接现在 attach 在 `address` 处的 session 上，`name`
是它的显示名。place 是组时，client 由此得知 attach 到了哪个 session。

### Sessions

回答 `List`。每条记录为：

| 字段 | 类型 | |
|---|---|---|
| 地址 | `address` | |
| 显示名 | `string` | 可以为空 |

记录按组名排序，组内按 id 排序。

### Ok

回答一个成功的 `Rename`、`Kill`、`Send` 或 `Switch`；也是 `History` 回答的
结尾。

### Error

回答一个失败的请求；或者是 daemon 关闭连接前的最后一个包。

| 错误码 | 名称 | 含义 | 详情 |
|---|---|---|---|
| 0 | Version | daemon 使用另一个协议版本 | 0 |
| 1 | NoGroup | 没有这个组 | 0 |
| 2 | NoSession | 没有这个 session | 0 |
| 3 | Invalid | 包格式错误 | 0 |
| 4 | Spawn | session 的进程无法启动 | errno |
| 5 | Unsupported | 包的类型未知，或不属于这种连接 | 该类型 |
| 6 | NoClient | session 没有 session 连接 | 0 |

### Text

`History` 回答的一部分。各部分按顺序拼起来就是全文。

## 终端的包

### Input

用户的操作产生的字节：按键、鼠标点击、粘贴。原样写入 PTY。发送者不是 leader
时，成为 leader，PTY 随之采用它终端的尺寸。

### Report

终端自己发出的字节：对查询的应答、焦点变化、鼠标移动、按键松开。发送者是
leader 时原样写入 PTY，否则丢弃。

### Resize

client 终端的尺寸变了。发送者是 leader 时，PTY 随之改变。

### Pause

停止输出，直到下一个 `Resume`。这期间 session 产生的输出不为这个连接保留。暂
停的连接仍然 attach，是 leader 的仍是 leader。

### Resume

恢复输出：随后的 `Output` 先重画 session 的当前画面，再送达新产生的输出。
`size` 是 client 终端的尺寸，按 `Resize` 处理。

## 输出和事件

### Output

供 client 原样写到终端的字节，只在流动状态下送达。client 不能、也不需要区分
重画的字节与新产生的字节。比一个包大的画面分成多个包。

### Exited

session 的进程退出了，session 已不存在。daemon 随后关闭连接。

| 种类 | 值 |
|---|---|
| 0 | 退出码 |
| 1 | 结束进程的信号 |

### Go

有人通过 `Switch` 请这个连接的终端去 attach `place`，见
[client 的处理](#client-的处理)。

## client 的处理

daemon 的行为由上文规定。client 另有以下义务和约定：

- **区分 `Input` 与 `Report`。** 终端发来的字节由 client 按 [Input](#input)
  和 [Report](#report) 的定义分开发送。
- **拆分过长的内容。** 超过包长上限的 `Send` 和 `Input` 拆成多个包，按顺序
  发送。
- **先建后拆。** 要把终端换到另一个 session 时，client 新开一条连接并
  `Attach`，期间旧的 session 连接照常输出。读到 `Attached` 后，改用新连接，
  关闭旧连接；新连接的重画会覆盖旧的画面。读到 `Error` 时，关闭新连接，终端
  留在原处。用户在切换发起之后敲的键属于切换之后：client 先留着，切换落定后
  发往终端所在的 session。新建 session 时，目录可用 Of 指向旧的 session，使
  新 session 从同一个目录开始。
- **响应 `Go`。** 收到 `Go` 时，用自己终端的尺寸和环境、Of 指向当前 session
  的目录，按先建后拆换到这个 place。已经在换 session 时，忽略 `Go`：用户自己
  的选择优先。
- **处理 `Exited`。** 收到 `Exited` 后，session 连接随即被关闭。之后怎么做由
  client 决定：结束，或用新连接 attach 别处。
- **把未知的错误码当作错误。**
- **无法解析的包。** 收到无法解析的包时，关闭连接。

## 错误

以下情况的包是格式错误的：

- 长度超过上限，或与内容不完全吻合；
- 某个字段的值没有定义；
- 字符串不是 UTF-8；
- 非空的环境不以 0 字节结尾。

daemon 对格式错误的包回答 `Error` `Invalid`；对类型未知、或不属于这种连接的包
回答 `Error` `Unsupported`；对其他版本的包回答 `Error` `Version`。然后关闭连
接：此后的包已无法可靠地理解。

头部和 `Error` 包在所有版本中布局相同，所以版本不一致总能被报告。client 和
daemon 是同一个二进制，只有 daemon 跨越升级继续运行时才会出现版本不一致。

## 示例

`>` 由 client 发送，`<` 由 daemon 发送。同一行的包是一次写入。涉及多条连接
时，以 `A>`、`B<` 等标明连接。

attach 到还不存在的组 `work`：

```
> Attach(Group "work", 120x40, Home, "TERM=xterm-kitty\0")
< Attached(work:0, "")
< Output(<画面>)
< Output(<新的输出>)
> Input("ls\r")
< Output("ls\r\n...")
```

同一条连接，稍后。一个 popup 借用终端：

```
> Pause
> Resume(100x30)
< Output(<画面>)
```

终端在 `work:0` 上，连接为 A。查询相邻的 session，然后换过去：

```
B> List
B< Sessions(work:0 "", work:1 "build")
B> Attach(Session work:1, 100x30, Of work:0, "TERM=xterm-kitty\0")
A< Output(<work:0 的输出>)
B< Attached(work:1, "build")
B< Output(<画面>)
   (client 改用 B，关闭 A)
```

在组中新建 session，从 `work:1` 的工作目录开始：

```
C> Attach(New "work", 100x30, Of work:1, "TERM=xterm-kitty\0")
C< Attached(work:2, "")
C< Output(<画面>)
   (client 改用 C，关闭 B)
```

换到一个不存在的 session。终端留在 C 上：

```
D> Attach(Session work:9, 100x30, Of work:2, "TERM=xterm-kitty\0")
D< Error(NoSession)
   (client 关闭 D)
C< Output(<work:2 的输出>)
```

结束一个 session、向 session 输入、打印 session 的内容，各用一条连接：

```
> Kill(work:1)
< Ok
```

```
> Send(work:1, "make\r")
< Ok
```

```
> History(work:1, 纯文本, 2000)
< Text("$ make\n...")
< Text("...")
< Ok
```

attach 的 session 结束了，client 换到组中最近使用的 session。若组中已没有
session，回答是 `Error` `NoGroup`，client 结束：

```
A< Exited(退出码 0)
   (daemon 关闭 A)
B> Attach(Last "work", 100x30, Home, "TERM=xterm-kitty\0")
B< Attached(work:0, "")
B< Output(<画面>)
```

`work:1` 中的 shell 请用户所在的终端换到组 `notes`：

```
S> Switch(work:1, Group "notes")
S< Ok
```

`work:1` 的 leader，连接 A，随后收到 `Go`，按先建后拆换过去：

```
A< Go(Group "notes")
B> Attach(Group "notes", 100x30, Of work:1, "TERM=xterm-kitty\0")
B< Attached(notes:0, "")
B< Output(<画面>)
   (client 改用 B，关闭 A)
```

两个终端 attach 在同一个 session 上，A 是 leader。B 的终端应答了一个查询，随
后用户在 B 中按了键：

```
B> Report("\e[?62;22c")     丢弃：B 不是 leader
B> Input("q")               写入 PTY；B 成为 leader，PTY 采用 B 的尺寸
```
