# 仓库地址与协作方式

- 远端：`https://github.com/hhym/mu-rs`（private，GPL-2.0-or-later）
- 默认分支：`master`，本机 `mu-rs/` 已 track `origin/master`
- 发布：`v0.1.0` 已挂两个 Linux 包

日常提交：

```sh
git add -A && git commit -m "feat: ..." && git push
```

下面是别人拿到这个仓库 / 换机器时的做法。


代码已经在本机初始化为一个正经的 git 仓库（`mu-rs/`，2 个提交，61 个文件，含 GPL-2.0 许可证），只差远端。

## 情况一：你已经在 GitHub 建好空仓库

在本机 `mu-rs/` 里执行：

```sh
git remote add origin git@github.com:hhym/mu-rs.git
git push -u origin master
```

（HTTPS 方式把地址换成 `https://github.com/hhym/mu-rs.git` 即可。）

## 情况二：从别处拿到这个仓库

`mu-rs-git.bundle` 是完整的仓库快照（含提交历史），拷到任何一台机器：

```sh
git clone mu-rs-git.bundle mu-rs
cd mu-rs
git remote set-url origin git@github.com:hhym/mu-rs.git   # clone 出来的 origin 指向 bundle,先改指向
git push -u origin master
```

## 仓库里没有的东西

| 被忽略 | 原因 |
| --- | --- |
| `target/`、`dist/` | 构建产物 |
| `*.zip`、`*.tar.gz` | 分发包 |
| `samples/` | 测试音频，由 `scripts/gen-samples.sh` 生成，其中含一首带版权的曲子，不适合公开分发 |

所以克隆下来后要跑测试，先执行 `scripts/gen-samples.sh` 生成测试音频。

## 建议的仓库设置

- 描述：`μ · Mu 的 Rust + Slint 重写（原 Kreogist/Mu，C++/Qt5）`
- 许可证：GPL-2.0-or-later（`LICENSE` 已就位）
- 话题：`rust` `slint` `music-player` `audio-player` `rewrite`
- 若要公开：注意本仓库是原 GPL-2.0 项目的衍生作品，需保持 GPL 并注明来源（README 里已注明原项目版权归 Kreogist Dev Team）