<p align="center"><img alt="SQLQuay" src="assets/sqlquay.png" width="88"></p>

# SQLQuay for Winc

在 Winc 里读 SQL 时，把鼠标停在表名上看字段和注释，当前行才显示「预览数据」，点击查看样本。无需执行当前 SQL。

[中文使用说明](plugins/sqlquay/README.zh-CN.md) · [English guide](plugins/sqlquay/README.md) · [更新记录](plugins/sqlquay/CHANGELOG.md)

## 支持范围

| 能力 | 适用对象 |
| --- | --- |
| 浏览、查看结构、运行单条只读查询 | SQLite、PostgreSQL、MySQL、MariaDB、SelectDB |
| 多连接保存、系统凭据存储、窗口内切换 | 阿里云 SelectDB FE、MySQL、MariaDB、PostgreSQL |
| 表名悬停、行尾与工具栏预览 | SelectDB 内部 OLAP 表、MySQL / MariaDB InnoDB 表、PostgreSQL 普通表 |

插件 ID 是 `poco1010.sqlquay`，与 Winc 官方 Database 分开安装、分开存储。不会导入其他插件的密码或连接。首次使用请单独配置。

## 本地构建与安装

需要 Winc 0.4.0 或更新版本、近期的稳定版 Rust 和系统编译工具。Linux 还需要 D-Bus 开发库、pkg-config 和可用的 Secret Service。

```sh
cargo build --release --locked -p sqlquay-winc
mkdir -p plugins/sqlquay/.winc-bin
install -m 755 target/release/sqlquay-winc plugins/sqlquay/.winc-bin/sqlquay-winc
winc plugin check plugins/sqlquay
```

Windows 将 `target/release/sqlquay-winc.exe` 复制到 `plugins/sqlquay/.winc-bin/`。在 Winc「设置 → 插件 → 添加插件 → 加载开发插件」中选择 `plugins/sqlquay`。审核权限后启用。SQL 悬停还需要[配置语言服务](plugins/sqlquay/README.zh-CN.md#启用表名悬停)。

## 开发

```sh
cargo fmt --all --check
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked -- --skip sqlite::
```

上述测试跳过临时 SQLite 写入，使用模拟凭据存储。真实系统凭据测试需主动启用。仓库提供手动触发的 [GitHub Actions 构建](.github/workflows/build.yml)，为各平台打包程序，不自动发布 Release 或提交市场注册。

## 来源与许可

基于 [Winc Database 1.0.0](https://github.com/DEEIX-AI/winc-plugins/tree/native-v1.0.0/plugins/database) 与同版 [Winc 插件通信库](crates/winc-plugin)。品牌图标来自 [SQLQuay](https://github.com/POCO1010/sqlquay)。独立社区项目，按 [MIT](LICENSE) 许可分发。
