# Lodestone

Headless bots that join a Minecraft Java server and move around like players. Built to stress test servers. Supports 1.21.11 to 26.4.1 and picks the version automatically.

> [!NOTE]
> Lodestone is written by AI coding agents, directed and reviewed by its maintainers.

## Build

Needs Rust.

```sh
cargo build --release
```

## Run

Set `online-mode=false` and `white-list=false` in the server's server.properties, then:

```sh
./target/release/lodestone localhost:25565 -n 100 -d 10m
```

`-n` is the number of bots and `-d` how long to run. Stop any time with Ctrl+C. On Windows the binary is `target\release\lodestone.exe`.

## Config

`./target/release/lodestone init` writes a short `lodestone.toml`: join rate, view distance, terrain, chat, CSV output and the mix of movement styles. It is optional and read from the current folder.

## Report

```
[1m05s] online 980/1000 | in 412.3 Mbit/s | tps 19.98 | ping 3/9/31 ms | chat 41/90/210 ms | bot lag 1/2/4 ms | kicks 0 fails 0
```

- **tps** is the server tick rate seen by the bots
- **ping** and **chat** are p50, p95 and p99 round trips
- **bot lag** rising means the machine running Lodestone is the bottleneck

A summary prints at the end.

## Tips

- About 3 to 6 MB of chunks per bot join. 1000 bots can use a few Gbit/s.
- Set `terrain = false` in the config to save CPU with very many bots.
- On Paper or Spigot set `connection-throttle: -1` in bukkit.yml.

## New versions

`cargo xtask versions <id>` adds a version from the official server jar, then build again. Needs Java 21 or newer.

## License

GPL-3.0-only
