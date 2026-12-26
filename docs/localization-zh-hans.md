# LightCraft 简体中文界面

LightCraft 支持多种界面语言（完整列表见 [localization.md](localization.md)），简体中文的语言代码为 `zh-hans`，设置保存在 `ui.json` 的 `language` 字段中。

- 通过 **设置 → 常规 → 语言** 切换，选择立即生效并保留到下次启动。
- 正文字重与半粗体使用 SIL OFL 许可的 **Noto Sans CJK SC**（简体中文）。
  字体不在本仓库，而托管于 [storytold/craft-fonts](https://github.com/storytold/craft-fonts)；
  使用可选构建输入 `CRAFT_FONTS_DIR=../craft-fonts` 时（所有正式发布版均包含）会自动内嵌。
  不指定该输入时程序照常构建运行，但中文与日文缺少字形，会显示为方框——语言列表中仍会保留这些选项，
  未内嵌字体时构建会打印一条 `cargo::warning` 提示。
- 翻译仅作用于显示层：命令 ID、照片文件名、模板占位符与用户输入的元数据均不做改动。
- 尚未翻译的底层技术性错误、部分补充说明与发行说明仍以英文显示。
- 网页版将 Noto Sans CJK SC 作为独立的 `lightcraft_zh_hans.otf` 文件随站点分发，在页面启动时按需加载，
  既可正常显示简体中文，也避免将约 16 MB 字体打入受单文件体积限制的 WASM 中。部署时需上传整个
  `target/web-site/` 目录。未指定 `CRAFT_FONTS_DIR` 的开发构建仍缺少中文字体。
- 日期分组标题与拍摄时间按中文习惯显示（如 `2026年9月20日 星期日`）。

## 术语约定

简体中文界面采用摄影后期与中文图像编辑领域的通用标准术语，兼顾专业准确与表达自然流畅，避免生硬直译。新增或修改译文时请统一遵循以下约定：

| 英文 | 简体中文 | 说明 |
|---|---|---|
| Light / Color / Effects / Detail / Optics / Geometry | 光效 / 颜色 / 效果 / 细节 / 光学 / 几何 | 编辑分区名称；`Lens Corrections` 译为“镜头校正”以区分 `Optics` |
| Exposure / Vibrance / Dehaze | 曝光度 / 自然饱和度 / 去除薄雾 | 调色滑块标准译名；拍摄参数叠加中的 `Exposure` 保留“曝光” |
| Highlights / Lights / Darks / Shadows | 高光 / 亮色调 / 暗色调 / 阴影 | 色调曲线四区间，避免 `Lights` 与 `Highlights` 重名 |
| Luminance | 明亮度 | HSL、颜色分级与蒙版范围统一使用“明亮度”，不混用“明度”“亮度” |
| Distortion / Vignette (Vignetting) | 畸变 / 晕影 | 镜头光学统一用“畸变”“晕影”，不用“扭曲” |
| Targeted Adjustment | 目标调整 | 对应画布上直接拖动调整色相/曲线的目标调整工具，勿译为“局部调整” |
| Visualize Spots / Spots | 显示污点 / 污点 | 统一使用“污点”，不用“斑点” |
| Crop / Straighten / Constrain Crop | 裁剪 / 拉直 / 限制裁剪 | 统一使用“裁剪”，不用“裁切” |
| Paint overlay (Vignette style) | 绘画叠加 | 晕影样式（高光优先 / 颜色优先 / 绘画叠加） |
| Intent / Perceptual / Relative | 渲染意图 / 感知 / 相对 | 软打样与色彩管理术语 |
| Detail View / Loupe Overlay | 放大视图 / 放大视图叠加 | 与“细节”编辑分区区分 |
| Photo Grid / Square Grid / Filmstrip | 照片网格 / 方形网格 / 胶片窗格 | 视图与底部缩略图条名称保持一致 |
| Culling / Assisted Culling / Survey | 挑片 / 辅助挑片 / 筛选视图 | 区分挑片、筛选视图与筛选器 |
| Filter / Filter Bar / Clear Filters | 筛选器 / 筛选栏 / 清除筛选器 | 全站统一用“筛选器”，不混用“过滤器” |
| Quick Collection / Collection | 快速收藏夹 / 收藏夹 | 统一使用“收藏夹”，不混用“集合”“收藏集” |
| Flag / Pick / Reject / Unflag | 旗标 / 留用 / 排除 / 取消旗标 | 旗标状态标准译名 |
| Build Previews | 构建预览 | 统一用“构建”，不混用“生成” |
| Slideshow | 幻灯片放映 | 统一用“幻灯片放映”，不混用“幻灯片播放” |
| Quality / General / Copy | 质量 / 常规 / 复制 | 简体中文规范用词，不用“品质”“一般”“拷贝” |
| Bleach Bypass / Cross Process | 留银冲洗 / 正片负冲 | 摄影胶片标准术语 |
| Section | 分区 | 编辑分区、边栏分区统一用“分区”，不混用“板块”“区段” |

排版与语气：统一使用第二人称“你”；中文句内使用全角标点（`：`、`，`、`。`、`“”`、`（）`），快捷键提示使用半角括号加空格（如 `裁剪与旋转 (C)`），斜杠统一用 `/`，菜单路径统一使用 `→`（禁止使用字体缺失的 `▸`、`▾`、`✕`、`⋯`）。

## 翻译的维护

静态界面文字在 `crates/ui-egui/locales/zh-hans.json`，含运行时数值的文字在
`crates/ui-egui/locales/zh-hans-formats.json`。两者均以英文原文为键。

含数值的文字遵循以下约定：

- 每个译文都是普通的 Rust 格式字符串，构建时由 `format!` 对照调用点参数进行检查（占位符写错会编译失败）。
- **按名字**：`{n}`、`{label}`、`{total}` 等与英文原文中的名字保持一致。
- **按位置**：`{0}`、`{1}` … 对应调用点无名参数的先后顺序（从 0 开始），用于调整语序，
  例如 `Added {n} photo{} to “{}”` 译为 `已将 {n} 张照片添加到“{1}”{0:.0}`。
- 保留英文原文的格式说明（`{:.1}`、`{d:+}`、`{:.0}%`）。
- `format!` 不允许未使用的参数：英文用来表示单复数的参数（`"s"` / `""`）在中文里写成
  `{:.0}`（精度为 0 的字符串不输出任何内容）。

运行 `LIGHTCRAFT_LANGUAGE=zh-hans lightcraft-cli snapshot ...` 可渲染中文界面用于检查。

两份目录的占位符是否一致、字形是否齐全，由
`cargo test -p lightcraft-ui-egui i18n::tests` 验证（字形检查仅在指定 `CRAFT_FONTS_DIR` 时实际执行）。
缺少的译文会回退显示为英文，由 `i18n::tests::translation_gaps_report` 列出，不会导致测试失败。
