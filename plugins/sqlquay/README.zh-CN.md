# SQLQuay for Winc

[English](README.md) · 简体中文

在 Winc 中查看数据库、检查 SQL 里的表结构并预览数据。支持 SQLite、PostgreSQL、MySQL、MariaDB 和阿里云 SelectDB。连接管理、表名悬停和行尾数据预览目前面向 SelectDB。

## 第一次使用

1. 在命令面板或 SQL 文件工具栏中打开「SQLQuay · 连接」。
2. 选择 SelectDB，填写 FE 地址、端口（默认 9030）、用户名、库名和密码。也可使用 MySQL 格式的连接串。请将密码单独填入密码框。
3. 点击「保存连接并记住密码」，再点「连接」。保存本身不会修改最近成功的连接。以后可以通过下拉框切换连接，或通过「忘记所选连接」删除配置和对应的系统凭据。

只点「保存连接」可保留非敏感参数，但没有已保存密码的连接不能自动预览。MySQL 和 MariaDB 的普通地址使用标准驱动；只有匹配阿里云 SelectDB FE 域名的地址使用 SelectDB 文本协议。请选择只读账号。在 URL 中加入 `sslmode=verify-full` 可要求 TLS 并验证证书和主机名。默认 `prefer` 不验证证书，服务端不支持 TLS 时允许明文连接。

## 启用表名悬停

在 Winc 启用 LSP 模块，把以下配置合入本机设置。保留其他语言的设置，并将路径替换为 SQLQuay 的实际程序路径。Windows 使用 `sqlquay-winc.exe`。

```json
{
  "lsp": {
    "enabled": true,
    "commands": {
      "sql": {
        "command": "/absolute/path/to/poco1010.sqlquay/.winc-bin/sqlquay-winc",
        "args": ["--sql-hover"]
      }
    }
  }
}
```

打开本地 SQL 文件，在 `FROM` 或 `JOIN` 后的表名上停留，只查看字段、类型和注释。结构在内存中缓存 120 秒。点行尾「预览数据」查看样本；同一行有多张表时，先选一张。也可把光标放在表名上，点工具栏「SQLQuay · 表结构」，再点「数据」。

## 数据访问与权限

- 插件进程在本机运行。文档权限用于在本地解析打开的 SQL、取得选区，以及打开用户选择的 SQLite 文件和临时结果页。不会扫描项目环境文件。命令权限用于安排结果窗格。通过 SSH 打开 SQLite 时，Winc 可复制不超过 256 MiB 的文件到本机。
- 数据库连接由插件直接发往用户指定的服务器。只有执行手动查询时才发送所选查询文本。悬停不执行编辑器里的 SQL，也不读取数据行。预览根据解析出的表名生成元数据查询，点数据预览后才读取样本。
- 行尾与表结构页的样本预览只支持当前已保存连接中的内部物理表。先对不含 LIMIT 的显式列投影执行 EXPLAIN，要求仅一次 OLAP 扫描且估算明确、不超过 1,000 万行。样本最多 8 列、100 行，带 5 秒查询限时，同一时刻只运行一个预览请求。没有有效估算、连接不匹配或超限时拒绝读取；超时不重试。
- 字段名过滤不能识别所有敏感内容。上述扫描限制不适用于普通浏览或手动 SQL。手动查询只允许单条只读语句，部分方言可能不支持。「停止接收」不保证服务端终止。
- 配置存于 Winc 用户目录下的 `poco1010.sqlquay/connections.json`。密码单独存于操作系统凭据服务，不与其他插件共享。查询结果仅存于内存。用于打开结果标签的临时 `.sqlquay-result` 文件为空，窗口绑定与查询锁不保存结果。

这是独立的社区插件，基于 [Winc Database](https://github.com/DEEIX-AI/winc-plugins/tree/native-v1.0.0/plugins/database)，采用 [MIT 许可证](LICENSE)。
