# minicoredump

极简 coredump 收集器，从标准输入接收 core，原样保存到路径：

```text
/var/lib/minicoredump/20261115-203045.core.12345.aBcD12
```

文件名依次为崩溃时间、PID、随机后缀。

## 安装

需要 Meson，默认安装到 `/usr/local`，还需要创建对应的目录：

```sh
meson install -C build
install -d -m 0700 -o root -g root /var/lib/minicoredump
```

## 内核

先记录现有配置，避免覆盖仍需使用的处理器：

```sh
sysctl -n kernel.core_pattern
sysctl -n kernel.core_pipe_limit
```

安装的示例配置为：

```ini
kernel.core_pattern = |/usr/local/bin/minicoredump %t %P
kernel.core_pipe_limit = 4
```

确认后由 root 显式加载：

```sh
sysctl -p /usr/local/share/minicoredump/minicoredump.sysctl.conf
```

