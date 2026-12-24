# RustDisk — 超高性能跨平台磁盘空间扫描器

基于纯 Rust + `eframe/egui` 原生 GUI + `Rayon` 并行工作窃取线程池构建的超高速磁盘空间分析工具，支持 **Windows / macOS / Linux**。

## 核心特性

- **自动列出所有磁盘**：显示盘符/挂载点、卷标、文件系统、SSD/HDD 类型、已用/可用空间及彩色容量条，点击 **「⚡ 点击分析」** 即可全速扫描，也支持选择任意目录扫描。
- **超高性能并行扫描引擎**：
  - 采用 **Rayon 工作窃取线程池** 并发遍历目录树，充分释放多核 CPU 与 SSD I/O 吞吐（百万级文件仅需数秒）。
  - **无锁子树归并 + 扁平化 Arena (`Vec<FileNode>`)**：扫描阶段避免全局锁竞争，扫描完成后线性拍平为连续内存布局，降低内存占用并提升缓存命中率。
  - **系统专项优化**：Windows 下使用原生 Win32 API 完整枚举所有磁盘，自动跳过符号链接与 Reparse Points 防止死循环和重复计算；macOS/Linux 自动过滤系统重复挂载卷。
  - **实时原子进度反馈**：实时显示已扫描大小、文件数、目录数、扫描速率（文件/秒），支持随时停止。
- **四种交互式分析视图**：
  1. **📁 目录与文件列表**：虚拟滚动（海量文件流畅浏览）、面包屑导航、按大小/名称/文件数排序、当前目录过滤、一键在系统文件管理器定位或复制路径。
  2. **🔎 全局搜索**：顶部常驻搜索框 + 独立全局搜索页，多线程毫秒级实时搜索全盘文件与文件夹，支持多关键字空格分隔、文件/文件夹筛选、最小体积筛选（`> 10 MB` ~ `> 1 GB`）以及常用后缀一键筛选。
  3. **🧱 空间矩形图 (Treemap)**：Squarified Treemap 算法实时可视化空间占用，悬停查看详情，点击目录直接下钻。
  4. **🔥 大文件排行 & 类型统计**：全局 Top 200 最大文件排行与按扩展名汇总的空间占比分析。

## 下载预编译版本

直接前往本仓库的 **Releases** 页面下载对应系统的预编译程序：
- **Windows (x64)**：`RustDisk.exe` / `RustDisk-windows-x64.zip`
- **macOS (Apple Silicon / Intel)**：`RustDisk-macos-arm64.tar.gz` / `RustDisk-macos-x64.tar.gz`
- **Linux (x64)**：`RustDisk-linux-x64.tar.gz`

## 从源码编译

确保已安装 [Rust 工具链](https://www.rust-lang.org/)，然后执行：

```bash
git clone https://github.com/<your-username>/rust-disk-scanner.git
cd rust-disk-scanner
cargo run --release
```

### 各平台一键打包脚本

- **Windows**：`cargo build --release`，产物位于 `target/release/disk-scanner.exe`。
- **macOS**：运行 `./scripts/build-macos.sh` 生成 `dist/RustDisk.app`。
- **Linux**：运行 `./scripts/build-linux.sh` 生成 `dist/RustDisk`（Ubuntu/Debian 需先安装 `libgtk-3-dev` 等依赖，见脚本注释）。
