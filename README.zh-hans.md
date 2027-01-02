<p align="center">
  <a href="https://getartcraft.com/">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="docs/brand/artcraft-logo-white.svg">
      <img alt="ArtCraft" src="docs/brand/artcraft-logo.svg" width="200">
    </picture>
  </a>
</p>


<p align="center">
  <img src="assets/app-icon/hicolor/256x256/apps/ai.storyteller.lightcraft.png" width="128" height="128" alt="LightCraft 图标：琥珀色方砖上的雕版猞猁">
</p>

<h1 align="center">LightCraft</h1>

<h3 align="center">你的照片，你的像素，你的设备。</h3>

<p align="center">
  <a href="README.md">English</a> ·
  <a href="README.zh-hans.md">简体中文</a> ·
  <a href="README.zh-hant.md">繁體中文</a>
</p>

<p align="center">
  <b>照片图库与 RAW 后期处理：一款开源、非破坏性的照片图库与 RAW 显影工具，完全使用纯 Rust 构建。</b><br>
  在 macOS、Windows 和 Linux 上原生运行，可通过 WebAssembly 在浏览器中使用，并支持由 AI 智能体通过 MCP 端到端驱动。
</p>

<p align="center">
  <img alt="Pure Rust" src="https://img.shields.io/badge/pure-Rust-f2a516?style=flat-square&logo=rust&logoColor=white">
  <img alt="macOS, Windows, Linux and Web" src="https://img.shields.io/badge/macOS%20%C2%B7%20Windows%20%C2%B7%20Linux%20%C2%B7%20Web-8a5800?style=flat-square">
  <img alt="MCP server included" src="https://img.shields.io/badge/MCP-ready-8a5800?style=flat-square">
  <img alt="License: MIT OR Apache-2.0" src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-8a5800?style=flat-square">
  <a href="ROADMAP.md"><img alt="Status: young and moving fast" src="https://img.shields.io/badge/status-young%20%26%20moving%20fast-f2a516?style=flat-square"></a>
  <br>
  <a href="https://sonarcloud.io/project/overview?id=storytold_lightcraft"><img alt="Scanned by SonarCloud" src="https://img.shields.io/badge/Scanned_by-SonarCloud-4b9fd5?style=flat-square&logo=sonarqubecloud&logoColor=white"></a>
  <a href="https://coderabbit.ai"><img alt="Reviewed by CodeRabbit" src="https://img.shields.io/coderabbit/prs/github/storytold/lightcraft?style=flat-square&label=Reviewed%20by%20CodeRabbit&logo=coderabbit"></a>
</p>

<p align="center">
  <a href="https://discord.gg/artcraft"><img alt="Join the ArtCraft community on Discord" src="https://img.shields.io/badge/Join%20us%20on%20Discord-5865F2?style=for-the-badge&logo=discord&logoColor=white" height="40"></a>
</p>

<p align="center">
  <a href="https://getartcraft.com/apps/lightcraft"><b>getartcraft.com 上的 LightCraft</b></a> ·
  <a href="https://getartcraft.com/">ArtCraft</a> ·
  <a href="https://getartcraft.com/apps">全部 Crafting Apps</a>
</p>

<br>

<p align="center">
  <img src="docs/images/hero-tetons.jpg" alt="LightCraft 的编辑视图：放大视图中显示安塞尔·亚当斯的《特顿山脉与蛇河》，右侧展开亮度与效果面板，底部胶片窗格显示四张示例照片" width="100%">
  <br>
  <sub><i>安塞尔·亚当斯，《特顿山脉与蛇河》（1942）。公有领域，美国国家档案馆。使用 LightCraft 后期处理。</i></sub>
</p>

> [!NOTE]
> **ArtCraft 是一个汇聚各领域创作者的社区。** 无论你从事数字艺术、生成艺术、音乐还是游戏创作 &mdash;
> 只要你在创造，你就是我们中的一员。**[欢迎来 Discord 打个招呼](https://discord.gg/artcraft)。**

<p align="center">
  <a href="#edit-like-you-mean-it">编辑</a> ·
  <a href="#color-grading-the-cinematic-way">颜色分级</a> ·
  <a href="#before--after">修改前后对比</a> ·
  <a href="#masking-that-goes-where-you-point">蒙版</a> ·
  <a href="#presets-profiles--the-color-mixer">预设</a> ·
  <a href="#organize-everything">图库</a> ·
  <a href="#built-for-agents">智能体与 MCP</a> ·
  <a href="#fast-native-private">性能</a> ·
  <a href="#feature-status">功能状态</a> ·
  <a href="#quick-start">快速开始</a> ·
  <a href="ROADMAP.md">路线图</a> ·
  <a href="#downloads">下载</a> ·
  <a href="#the-crafting-apps">Crafting Apps</a>
</p>

<br>

## Edit like you mean it

LightCraft 将完整的数字暗房融入单个原生应用之中。每一项调整均为**非破坏性**操作，原始文件始终完好无损。
所有滑块均经过**场景参考、宽色域、32 位浮点管线**渲染：高光如胶片般柔和过渡，阴影提亮而不产生光晕，
从拍摄到导出始终保持纯净色彩。

<table>
<tr>
<td width="50%" valign="top">

### ☀️ 亮度
**曝光度、对比度、高光、阴影、白色色阶、黑色色阶**，配合边缘感知的局部色调映射（基于对数亮度的引导滤波）。
将高光拉至 −100 即可自然找回过曝天空的细节，不会出现普通曲线常见的灰色光晕。

### 🎨 颜色
通过**色温**与**色调**调节**白平衡**（RAW 使用开尔文色温，JPEG 使用相对值），提供预设、自动以及一点即中和的
**白平衡吸管**。包含保护肤色的**自然饱和度**、**饱和度**、8 色段**颜色混合器**（色相 / 饱和度 / 明亮度），
以及带混合与平衡滑块的三向**颜色分级**色轮。所有色彩运算均在现代感知色彩空间 OkLCh 中完成。

</td>
<td width="50%" valign="top">

### ✨ 效果
增强精细细节的**纹理**、提升中间调层次的**清晰度**、**去除薄雾**（暗通道先验配合引导滤波细化；
拉至负值可增添柔和氛围感）、支持高光优先、圆度与羽化的裁剪后**暗角**，以及分辨率无关、可调大小与粗糙度的
胶片**颗粒**。

### 📈 色调曲线
带可调分割点的参数化区域曲线，**外加** RGB 及红、绿、蓝单通道点曲线。曲线在算法构造上严格保持单调，
不会意外出现影调反转。

</td>
</tr>
</table>

<p align="center">
  <img src="docs/images/curve-tetons.jpg" alt="亮度面板下方展开的色调曲线，RGB 点曲线上绘制了一条平缓的 S 形曲线，应用于《特顿山脉与蛇河》" width="100%">
  <br>
  <sub>位于亮度滑块正下方的 RGB 点曲线，微调出平缓的 S 形反差。<i>安塞尔·亚当斯，1942（公有领域）。</i></sub>
</p>

<br>

## Color grading, the cinematic way

使用自由拖动的色轮，分别对阴影、中间调与高光进行分离色调。下图中，只需两次拖动，多萝西娅·兰格的
*《移民母亲》* 便呈现出温暖的暗房印相影调（高光 42°，阴影 28°）。

<p align="center">
  <img src="docs/images/grading-migrant-mother.jpg" alt="中间调、阴影和高光的颜色分级色轮，旁边是多萝西娅·兰格的《移民母亲》，调出了温暖的印相影调" width="100%">
  <br>
  <sub>颜色面板中的阴影、中间调与高光色轮。<i>多萝西娅·兰格，《移民母亲》（1936）。公有领域，美国国会图书馆。</i></sub>
</p>

<br>

## Before & after

按 <kbd>\\</kbd> 切换查看原图，按 <kbd>Y</kbd> 并排对比，或按 <kbd>Shift</kbd>+<kbd>Y</kbd> 分屏对比。
以下每一张均为 LightCraft 真实截图，由智能体通过[控制通道](#built-for-agents)自动截取。

<table>
<tr>
<td width="50%"><img src="docs/images/ba-tetons.jpg" alt="《特顿山脉与蛇河》的并排修改前后对比：修改后云层层次更深沉，河岸阴影更通透"><br><sub><b>《特顿山脉与蛇河》。</b> 高光 −45、阴影 +38、清晰度 +28、去除薄雾 +18。<i>安塞尔·亚当斯，1942（公有领域）。</i></sub></td>
<td width="50%"><img src="docs/images/ba-migrant-mother.jpg" alt="《移民母亲》的并排修改前后对比：修改后色调更温暖，阴影得到提亮"><br><sub><b>《移民母亲》。</b> 阴影 +42、纹理 +18、分离色调、暗角。<i>多萝西娅·兰格，1936（公有领域）。</i></sub></td>
</tr>
<tr>
<td width="50%"><img src="docs/images/ba-earthrise.jpg" alt="《地出》的并排修改前后对比：月球地平线上升起的地球，修改后略暖且色彩更饱满"><br><sub><b>《地出》。</b> 去除薄雾 +22、高光 −30、更暖的白平衡、自然饱和度 +22。<i>NASA / 比尔·安德斯，阿波罗 8 号，1968（公有领域）。</i></sub></td>
<td width="50%"><img src="docs/images/ba-blue-marble.jpg" alt="《蓝色弹珠》的并排修改前后对比：修改后暗部更深邃，云层细节更扎实"><br><sub><b>《蓝色弹珠》。</b> 高光 −38、黑色色阶 −20、去除薄雾 +15、自然饱和度 +30。<i>NASA，阿波罗 17 号，1972（公有领域）。</i></sub></td>
</tr>
</table>

<br>

## Masking that goes where you point

使用**画笔**涂抹（大小、羽化、流量、密度、擦除），拖放带可移动图钉的**线性渐变**与**径向渐变**，
或按**明亮度范围**、**颜色范围**、**天空**、**主体**与**背景**建立选区。通过**添加 / 减去 / 相交**灵活组合各个组件，
支持任意反相，每个蒙版均可调节 17 项局部参数（色温、色调、曝光度、对比度、高光、阴影、白色色阶、黑色色阶、
纹理、清晰度、去除薄雾、色相、饱和度、锐度、降噪、摩尔纹、去边）以及总体数量滑块。

桌面端的**对象**与**描述**蒙版采用 SAM 3 实现点选和文本提示选区，模型需单独安装；详见[模型安装与许可条款](docs/ai-masks.md)。
新建**主体**、**天空**和**背景**选区时，如已在本地安装 SAM 3 或配置了远程服务，LightCraft 也会使用该模型（天空使用 `sky` 提示词）；否则回退使用原有检测方法。已由模型生成的蒙版即使未安装模型也能正常渲染与导出。

<p align="center">
  <img src="docs/images/masking.jpg" alt="蒙版面板中有一个线性天空蒙版和一个径向阳光光晕蒙版；径向渐变以红色叠加层标出湖景照片中的太阳区域" width="100%">
  <br>
  <sub>叠加在线性“天空”蒙版之上的径向“阳光光晕”蒙版（色温 +40、曝光度 +0.50）。<i>照片来自 LightCraft 程序生成的演示图库。</i></sub>
</p>

<br>

## Presets, profiles & the Color Mixer

内置 41 款手工调制的预设（*黄金时刻、青橙色调、褪色哑光、硒调色、清晰风光* 等），每款均配有 0% 至 200%
的**数量**滑块。你可以将任意一组调整保存为自定义预设、添加到收藏夹，并在多张选中照片之间精准复制、粘贴或同步
你勾选的调整项。

<p align="center">
  <img src="docs/images/presets-mixer.jpg" alt="预设栏按黑白、颜色、胶片、风光、人像和风格分组，旁边是颜色面板，展开了 8 色段颜色混合器的紫色滑块" width="100%">
  <br>
  <sub>预设栏与 8 色段颜色混合器并排显示。<i>照片来自演示图库。</i></sub>
</p>

<table>
<tr>
<td width="50%" valign="top">

### ✂️ 裁剪、拉直与几何
支持自由或锁定长宽比（1:1、4:5、5:7、2:3、4:3、16:9、16:10、原始比例），拖动旋转拉直时自动在画面内保持
最大裁剪框，内置三分法 / 网格 / 黄金比例叠加参考线、翻转与 90° 旋转，以及垂直、水平、旋转、长宽比、
缩放与偏移等手动几何变换。

</td>
<td width="50%" valign="top">

### ⚫️ 黑白
一键（<kbd>V</kbd>）转为单色，配合 8 色段**黑白混合**轻松压暗天空或提亮枝叶。
之后还可以结合颜色分级，调出硒调、棕褐或分离色调的暗房印相质感。

</td>
</tr>
<tr>
<td width="50%"><img src="docs/images/crop-tetons.jpg" alt="《特顿山脉与蛇河》上的裁剪工具：拉直 +2.5° 的 16:9 裁剪框，搭配三分法参考线，右侧为几何滑块"><br><sub>拉直 +2.5° 的 16:9 裁剪框，搭配三分法叠加参考线。<i>安塞尔·亚当斯，1942（公有领域）。</i></sub></td>
<td width="50%"><img src="docs/images/bw-split.jpg" alt="沙丘的分屏修改前后对比：左侧为彩色原图，右侧为带清晰度、暗角与颗粒的黑白效果"><br><sub>分屏对比：左侧为彩色原图，右侧为叠加清晰度、暗角与颗粒的黑白效果。<i>演示图库。</i></sub></td>
</tr>
</table>

<br>

## Organize everything

轻量而不打扰的图库管理：**所有照片**、**最近添加**、**留用**、**按日期**、嵌套在**文件夹**中的**相册**，
以及**最近删除**。按 <kbd>0</kbd>–<kbd>5</kbd> 评星，按 <kbd>P</kbd> / <kbd>X</kbd> / <kbd>U</kbd>
设置旗标，按 <kbd>6</kbd>–<kbd>9</kbd> 设置颜色标签。搜索支持字段查询：
`rating:>3 flag:pick iso:>800 camera:x2 date:2026-04 keyword:mountains person:"Jane Doe"`；直接输入词语
也会匹配已命名的人脸、已分配关键字或其上级关键字的同义词，使用引号可将多个词作为整体匹配。例如，即使关闭了
同义词导出，搜索 `Zebra` 也能找到 **Zebra Crossing**，而 `kw:"Zebra Crossing"` 会完整匹配该同义词。
使用 `-keyword:Occasion` 可查找既不含 **Occasion** 也不含其任何下级关键字的照片（包括未加任何关键字的照片）。
它可以与其他字段组合，如 `keyword:Film -kw:"Family events"`，再选择 **文件 → 从筛选器新建智能相册…**，
就能得到一份随你不断标记关键字而逐步缩小的待整理列表。每个视图均支持按拍摄日期、导入日期、编辑日期、名称、
星级、大小或随机排序（稳定的随机顺序；通过 **视图 → 排序 → 重新随机排序** 可重新洗牌）。两端对齐的**照片网格**与
**方形网格**均采用虚拟化渲染，无论是四十张还是四万张照片都同样流畅。

**人物**视图按姓名归类已命名的人脸（包括从 XMP 读取的人名），人脸框可在放大视图中直接编辑。
桌面端的自动人脸检测与识别采用可选模型，可在 **设置 → 人脸** 中安装；应用本身不内置权重。详见[人脸模型与设置](docs/faces.md)。

<table>
<tr>
<td width="50%"><img src="docs/images/grid-demo.jpg" alt="24 张演示照片的两端对齐照片网格，带星级与旗标，左侧边栏为 Travel 2026 文件夹下嵌套的相册"><br><sub>照片网格：文件夹内嵌套相册，显示星级与旗标。<i>演示图库。</i></sub></td>
<td width="50%"><img src="docs/images/grid-pd.jpg" alt="方形网格，展示四张公有领域示例照片及其星级与留用旗标"><br><sub>四张公有领域示例照片的方形网格。</sub></td>
</tr>
<tr>
<td colspan="2"><img src="docs/images/info-earthrise.jpg" alt="《地出》的信息面板，显示文件名、2400 × 2400 的 JPEG 尺寸、星级、标题字段和相机元数据"><br><sub>信息面板：文件、尺寸、星级、标题、题注、版权与相机元数据。<i>NASA / 比尔·安德斯，《地出》，阿波罗 8 号，1968（公有领域）。</i></sub></td>
</tr>
</table>

<br>

## Built for agents

LightCraft 中的每一个菜单项、滑块、画笔笔触、裁剪手柄和按键都对应一条**命令**，具备稳定的 ID 与 JSON 参数。
图形界面、键盘快捷键、CLI、JSON-lines 控制通道以及 **MCP 服务器**全部通过同一入口分发。
AI 智能体可以完成挑片、调色、为天空建立蒙版并导出，还能直接*看到*处理结果。

```sh
lightcraft --control 7980 ~/Pictures/trip
```
```jsonc
{"method": "engine.execute", "params": {"command": "photo.flag",  "params": {"flag": "pick"}}}
{"method": "engine.execute", "params": {"command": "develop.set", "params": {"values": {"light.highlights": -45, "light.shadows": 38}}}}
{"method": "engine.execute", "params": {"command": "mask.add",    "params": {"kind": "radial", "center": [0.62, 0.4], "rx": 0.2, "ry": 0.14}}}
{"method": "ui.clickWidget",   "params": {"id": "slider:effects.clarity"}}       // 按名称驱动任意控件
{"method": "ui.pointer",       "params": {"events": [{"kind":"down","x":0.2,"y":0.3}, {"kind":"up","x":0.4,"y":0.3}]}}
{"method": "ui.screenshot",    "params": {"path": "after.png"}}
```

- **命令注册表。** `engine.commands` 列出所有可用命令；`develop.controls` 列出每个滑块的取值范围、
  默认值与当前值。
- **MCP 服务器。** `lightcraft-cli mcp` 将命令注册表开放给 Claude（或任意 MCP 客户端），并提供导入、
  查询、编辑、渲染（直接返回图像）与导出的辅助工具。蒙版没有单独的辅助工具，请通过 `command_run` 创建与编辑
  （例如 `mask.add`）。它既可以无界面独立运行，也可以连接到正在运行的应用，支持截图、点击和手势操作。详见 [docs/mcp.md](docs/mcp.md)。

  ```sh
  cargo build --release -p lightcraft-cli
  claude mcp add lightcraft -- "$PWD/target/release/lightcraft-cli" mcp ~/Pictures/shoot          # 无界面运行
  claude mcp add lightcraft-app -- "$PWD/target/release/lightcraft-cli" mcp --connect 127.0.0.1:7980  # 连接运行中的应用
  ```
- **可脚本化的 CLI：** `lightcraft-cli run --import in.dng develop.set control=light.exposure value=0.7 app.export
  path=out.jpg longEdge=2048` 可串联执行任意命令（无界面、针对已保存图库或连接运行中的应用），每条命令输出一行
  JSON 结果；`lightcraft-cli render in.dng -o out.jpg --set light.exposure=0.7 --preset …` 会返回包含输出路径、
  像素尺寸、附属文件路径与耗时（毫秒）的 JSON 结果。
- **所有操作均可撤销**，包括智能体执行的操作：一次滑块拖动（或脚本中的连续更新）合并为一步撤销记录。
- **联系表（原生应用 / CLI）：** 选中照片后选择 **文件 → 联系表 PDF…**，可设置 A4 或 Letter 纸张、横向布局、
  行列数及文件名题注，保存为分页 PDF 后使用 PDF 阅读器打印。导出应用当前编辑结果，每张照片完整适应画格且不二次裁剪，
  以 150 dpi、sRGB 渲染。后台导出支持取消，且绝不改动原始文件或 XMP 附属文件。CLI 调用示例：

  ```sh
  lightcraft-cli run --import ~/Pictures/shoot library.selectAll export.contactSheet path=Contact.pdf paper=a4 columns=3 rows=4 captions=true
  ```

  `export.contactSheet` 同样接受显式 `ids`、`landscape=true` 和 `paper=letter`，且仅在整份 PDF 生成成功后
  才会替换已有的输出文件。限制：最多 1,000 张照片、100 页、256 MiB；题注使用与水印相同的字体覆盖进行栅格化
  （中日韩文字需配合 craft-fonts），过长的文件名会在中间省略。这是一套轻量联系表工作流，
  并非打印驱动程序或自定义拼版编辑器。
- **打印排版（原生应用 / CLI）：** **文件 → 打印…** 可打开打印模块的排版编辑器，支持单张图像、联系表、
  图片包（自动排版可将单元格紧凑排布到各页）与自定义包（拖动和调整单元格大小、调整叠放顺序、吸附到单元格或网格），
  并提供缩放以填充 / 旋转以适应、照片边框与内描边、4 × 6 至 13 × 19 以及 A3 至 A5 或自定义纸张尺寸、边距、
  英寸 / 厘米 / 毫米 / 点标尺、页面背景、72–720 ppi 分辨率与自定义模板保存。**打印为 PDF…** 在后台渲染。
  所有操作均对应 `print.*` 命令（`print.get`、`print.set`、`print.cell.add`、`print.layout.autoLayout`、
  `print.exportPdf`、`print.template.save`…），CLI 与 MCP 均可直接驱动：

  ```sh
  lightcraft-cli run --import ~/Pictures/shoot print.set 'layout={"style":"picturePackage","page":{"paper":"8x10"}}' \
      print.cell.add width=5 height=7 print.cell.add width=2.5 height=3.5 print.layout.autoLayout print.exportPdf path=Package.pdf
  ```

  打印作业面板支持打印机 / 纸张 ICC 配置文件、渲染意图、黑点补偿、打印调整、锐化以及 8/16 位 PDF 输出。
  通过系统打印对话框直接打印以及页面叠加层（身份标识、水印、页码）尚未实现。
- **幻灯片放映：** **视图 → 幻灯片放映** 可全屏播放当前视图中的照片，支持淡入淡出、循环播放与随机顺序。
  **设置 → 幻灯片放映** 可配置布局、模板、背景、叠加层与片头片尾画面。原生导出支持 PDF、JPEG 序列及 MP4 / WebM
  封装的 AV1 视频；背景音乐与独立的幻灯片放映模块编辑器仍在规划中。详见 [docs/slideshow.md](docs/slideshow.md)。
- **每个控件均可寻址**（`ui.widgets`）并按名称点击，智能体操作的是真实用户界面，而非旁路接口。
- 本 README 中的截图均由 [`docs/showcase/`](docs/showcase/) 脚本端到端自动生成。
  协议规范见 [docs/control-protocol.md](docs/control-protocol.md)。

<br>

## Fast, native, private

- **纯 Rust，零 C 依赖。** 自研 RAW 解码器（DNG、佳能 CR2/CR3、索尼 ARW、尼康 NEF、富士 RAF 含 X-Trans、
  松下 RW2 / 徕卡 RWL、宾得 PEF、奥林巴斯 ORF）、自研色彩科学与图像处理管线。现已支持打开 JPEG、PNG、TIFF、
  WebP、PSD 合成图、JPEG XL、GIF（首帧）和 BMP；构建时启用 `--features heif` 还可打开 HEIC/HEIF 照片
  （HEVC 为构建时可选项，与 PhotoCraft 保持一致）。
- **场景参考与宽色域。** 内部采用线性 Rec.2020 浮点运算、Bradford 色适应白平衡、色域映射而非硬裁剪；
  RAW 具备胶片式高光肩部过渡，未修改的 JPEG 则像素级直通输出。
- **分辨率无关的编辑。** 半径与画笔大小均相对于图像尺寸计算，确保 400 px 预览、5K 显示器与 6000 万像素导出
  呈现一致效果。
- **GPU 加速，与 CPU 像素级一致。** 整条显影管线运行于 wgpu 计算着色器（Metal / Vulkan / DX12），
  并与 CPU 管线校验至误差不超过 1/255。在 Apple M4 Pro 上处理 2400 万像素 RAW 时：单次滑块拖动重绘约 4 ms，
  冷启动 250 万像素放大视图约 30 ms，全尺寸导出（含并行 JPEG 编码）约 0.3 s。无 GPU 时同一管线在全部 CPU 核心上
  并行运行，且仅重算受当前滑块影响的阶段。批量导出会并行处理多张照片，使一张照片的解码与编码与另一张的渲染重叠执行。
- **极速挑片。** 打开 RAW 文件后约 0.1 s 内即显示相机内嵌预览或缓存渲染，完整渲染随即呈现（2400 万像素约 0.2–0.5 s）。
  前后照片会在后台预加载，连续翻阅照片时每张仅约 50 ms。
- **后台渲染。** 独立工作线程池在 UI 线程之外渲染放大视图、修改前后对比及所有可见缩略图：拖动滑块时即时预览草稿，
  松手后立即渲染全质量画面。
- **本地优先。** 无需账号、不依赖云端、无遥测、无订阅。你的目录是一份只追加、人类可读的操作日志，随时可 diff、备份或重放。

<br>

## Feature status

LightCraft 还很年轻，正在快速演进：**Alpha 阶段**。**我们目前如实的完成度**（详见[路线图](ROADMAP.md)与
[docs/target-app-parity.md](docs/target-app-parity.md)）：

- **按功能项统计约达 82%**（核心功能 98%），逐项追踪记录于 [docs/parity-checklist.md](docs/parity-checklist.md)。
- **作为日常工具，整体完成度接近 61%，面向职业摄影师约 51%，日常轻度使用约 65%。** 单机处理 JPEG/DNG 以及大多数
  索尼 / 松下 / 富士 / 尼康 / 较早佳能机型的 RAW 体验已经非常出色；你的相机支持情况可查阅 [docs/raw-parity.md](docs/raw-parity.md)。
- **主要缺口：**
  - **相机色彩校准：** 索尼、尼康、松下、富士以及佳能 CR3 / CRW 的 RAW 会依据相机自带 JPEG 生成受保护的估算配置文件，并内置了 Canon EOS D60、ILCA-99M2、ILCE-7CR、ILCE-7M4、ILCE-7RM5、X-H2S、X-T4、Nikon Z 6II、Z 8、D5300、D750、D780 和 D90 配置文件；目前实测色卡校准仅覆盖一款机型（Canon EOS D60 的实测矩阵），其余 RAW 或拟合被拒绝的文件仍保留中性矩阵；
  - **暂不支持的 CR3 变体与尼康高效率 NEF：** 有内嵌 JPEG 预览时将以预览打开。LightCraft 现已支持从传感器数据解码[受支持的压缩奥林巴斯 ORF](docs/orf-compression.md) 以及富士无损 / 有损压缩 RAF；见[验证与已有图库重新加载说明](docs/raf-compression.md)；
  - **AI 质量与模型安装：** 对象 / 描述蒙版需可选安装 SAM 3 模型；新建主体、天空和背景选区在本地安装 SAM 3 或配置远程服务时也会使用该模型，否则回退至原有检测方法。AI 降噪支持拜耳阵列 RAW，可在同意条款后下载 RawNIND 权重或手动安装其他权重，但 X-Trans 降噪、线性 RGB 降噪与超分辨率尚未实现；详见 [AI 蒙版](docs/ai-masks.md) 与 [AI 降噪](docs/denoise.md)；
  - **网络图库：** 预览时仅读取 RAW 文件头（对于预览标签在文件靠后位置的 CR3 或 TIFF 类 RAW，则按稀疏读取计划精确读取所需区间）及其内嵌 JPEG（测试共享卷上从 56.5 MB 降至 5.9 MB，耗时从 10 s 降至 1 s），但*正式显影*仍需通过网络传输完整传感器数据；详见 [docs/raw-preview-reads.md](docs/raw-preview-reads.md)；
  - **屏幕 HDR 显示、视频导入 / 编辑，以及画册 / 地图模块视图。** 打印排版与色彩管理 PDF 导出已可用，但直接驱动打印机输出与页面叠加层尚未完成。幻灯片放映的播放与导出已可用，独立模块编辑器与音乐功能仍在规划中。
- **下一步计划：** 见[按优先级排列的缺口列表](docs/gaps.md)与[路线图](docs/roadmap.md)。

| 领域 | 状态 |
|---|---|
| 图库：相册、文件夹、智能相册、堆叠（含自动堆叠）、虚拟副本、星级、旗标、标签、筛选栏、搜索、排序、网格、胶片窗格 | ✅ |
| 挑片：比较（同步缩放）与筛选视图、自动前进、即时预览 | ✅ |
| 亮度、颜色、效果（暗角样式）、色调曲线（+ 优化饱和度、目标调整）、颜色混合器（+ 目标调整）、点颜色、颜色分级、校准、黑白 | ✅ |
| 蒙版：画笔、线性、径向、明亮度 / 颜色范围、添加 / 减去 / 相交；对象、描述、主体、天空与背景选区 | ✅ · 对象 / 描述需可选安装 SAM 3；主体 / 天空 / 背景在安装 SAM 3 或配置远程服务时使用该模型，否则回退至原有检测方法（[详情](docs/ai-masks.md)） |
| 裁剪、拉直工具 + 自动拉直、翻转、旋转、长宽比、叠加参考线 | ✅ |
| 配置文件（颜色、中性、鲜艳、风光、人像、黑白：自研风格）、预设、版本、历史记录、复制 / 粘贴 / 同步设置 | ✅ |
| 相机色彩：DNG 矩阵、受保护的相机 JPEG 色彩拟合及精选机型内置配置文件 | 🚧 实测校准与分机型覆盖仍不完整（[RAW 支持对照](docs/raw-parity.md)） |
| 原生 macOS 菜单栏（由命令注册表生成）、控制通道 + 每个控件可寻址、无界面 UI 快照 | ✅ |
| RAW：DNG、CR2、CR3（无损 CRX 拜耳及 0x100/0x200 版 C-RAW）、ARW、NEF（未压缩 + 无损 / 有损压缩，含分段后有损）、富士 RAF（未压缩 + 无损 / 有损压缩，拜耳 + X-Trans）、松下 RW2 / 徕卡 RWL / Panasonic RAW（从 DMC-LX1 到 DC-S1RM2 全系列格式）、宾得 PEF、奥林巴斯 ORF（未压缩、打包与受支持的无损压缩）、三星 SRW（未压缩）；支持所有格式（含 CR3）的内嵌预览 | 🚧 · 其他 CR3 变体、压缩 ORF / SRW 及尼康高效率 NEF 解码 ⬜（[RAW 支持对照](docs/raw-parity.md)） |
| 细节：锐化、明亮度 + 颜色降噪 | ✅ · AI 降噪 🚧（拜耳 RAW，同意条款后下载 RawNIND 权重；[配置说明](docs/denoise.md)），超分辨率 ⬜ |
| 污点移除 / 修复 / 仿制（自动选源）、非生成式填充、可编辑污点图钉、显示污点、红眼与宠物眼 | ✅ · 填充基于 PatchMatch；不含生成式填充 |
| 导出：JPEG / PNG / TIFF / 拼合 PSD / WebP / AVIF / JPEG XL / 原始或已渲染 DNG / 原始文件，支持尺寸调整、文件大小上限、输出锐化、命名模板、批量导出、元数据策略、文字或图像水印 | ✅ |
| HDR：带余量上限的 HDR 编辑、SDR 呈现、可视化 HDR；支持增益图 JPEG、PQ/HLG AVIF、PQ PNG/JPEG XL 与 32 位浮点 TIFF 导出 | ✅ · 屏幕 HDR 显示 ⬜ |
| 图库持久化（防崩溃操作日志 + 快照、后台压缩、保存失败上报）、磁盘缩略图缓存 | ✅ |
| 导入：在原位置添加 / 复制 / 移动、重命名与文件夹模板、相机与存储卡、重复检测、监视文件夹；本地文件夹浏览 | ✅ |
| MCP 服务器（无界面或连接运行中的应用、持久化图库）、CLI、控制通道 | ✅ |
| XMP 附属文件（读写、自动写入）、读取 `crs:` 显影设置、预设文件（`.lcpreset`、XMP 预设） | ✅ |
| 光学（畸变、暗角、自动 + 手动色差、去边、DNG 内嵌镜头校正、松下 / 徕卡 RW2 / RWL 畸变数据与尼康 Z 6II / Z 8 / Z f 畸变数据）、几何（变换、限制裁剪）、Upright 垂直校正（自动 / 水平 / 垂直 / 完整 / 引导式） | ✅ · 自研相机镜头配置文件 ⬜ |
| 照片合并：HDR（自动对齐、去重影）、全景（球面 / 圆柱 / 透视、边界变形、自动裁剪）、HDR 全景 → DNG | ✅ |
| GPU 管线（wgpu 计算，与 CPU 一致在 1/255 以内）、设备超限或出错时自动回退至 CPU | ✅ · 浏览器 WebGPU 🚧 |
| 人物视图、XMP 人脸姓名与可编辑人脸框；自动人脸检测与识别 | ✅ · 检测与识别需可选安装模型（[配置说明](docs/faces.md)） |
| GPX 轨迹日志自动标记与离线逆地理编码 | ✅ · 地名数据需下载 GeoNames 数据集；地图视图 ⬜ |
| 打印排版、图片包、模板与色彩管理 PDF 导出 | ✅ 排版 / PDF · 🚧 直接打印输出与页面叠加层 |
| 幻灯片放映播放、布局、叠加层、模板及 PDF/JPEG/AV1 导出 | ✅ 播放 · 🚧 独立模块编辑器与音乐（[详情](docs/slideshow.md)） |
| 视频导入 / 编辑与画册模块 | ⬜ |
| 网页版（通过 WASM 在浏览器中运行同一界面）：图库持久化于 OPFS/IndexedDB、Web Worker 渲染、导出下载 | ✅ · WebGPU 与 Safari/Firefox 测试 🚧 |

<sub>✅ 现已可用 · 🚧 进行中 · ⬜ 尚未开始</sub>

<br>

## Quick start

构建整个工作区（包括桌面版、网页版和 CLI）需要 Rust 1.95 或更高版本。

```sh
git clone https://github.com/storytold/lightcraft && cd lightcraft
cargo run --release -p lightcraft                       # 打开你的图库（图片文件夹中的 LightCraft Library；新图库初始包含演示照片）
cargo run --release -p lightcraft -- ~/Pictures/trip    # 导入照片（扫描文件夹并跳过重复项）
cargo run --release -p lightcraft -- --memory           # 临时内存演示会话（不写入任何文件）
cargo run --release -p lightcraft -- --control 7980     # 启用自动化控制通道
cargo run --release -p lightcraft -- --no-update-check  # 本次启动跳过更新检查（忽略“设置 → 常规”中的选项）
cargo xtask web --serve                                 # 在浏览器中运行同一应用：http://127.0.0.1:8080/
cargo run --release -p lightcraft-cli -- render photo.jpg -o out.jpg --set light.exposure=0.5
cargo xtask ci                                          # 运行 fmt、clippy、HEIF、测试、一致性、分层、资源与 WASM 检查
cargo xtask ci --quick                                  # 仅检查当前分支改动可能影响的部分（数分钟完成）
cargo xtask test -p lightcraft-raw --keep-going         # 仅运行测试（遵循 CI 资源上限）；运行全部二进制并列出每个失败项
```

`cargo xtask ci --quick` 会与 `origin/main` 的合并基线对比（可用 `--base REF` 指定其他基线），运行 fmt、clippy、
受影响 crate 的测试、分层和资源检查，并在改动涉及时追加 HEIF、一致性与 WASM 检查；若修改了 `Cargo.toml`、
`Cargo.lock` 或 lint 配置，则会执行全量测试。GitHub 会在每个 PR 上运行完整的 `cargo xtask ci`
（`.github/workflows/ci.yml`）。每台机器同一时间只允许运行一个 `ci` 实例：若在另一 worktree 中再次启动，
它会排队等待并显示正在运行的实例，因为多个并行执行反而总耗时更长。设置 `LIGHTCRAFT_CI_SLOTS=2` 可允许两个并发；
`LIGHTCRAFT_CI_LOCK=off` 可关闭锁机制。

CI 默认使用行表调试信息，并按启动时可用内存每 1.5 GB 分配一个构建任务（每个 CPU 核心至多一个；无法读取内存时默认为 4 个），
因此一台 8 GB、剩余 6 GB 内存的机器会使用 4 个任务，而可用内存紧张的机器会自动减少并发数。测试线程数随之调整，上限为 4。
在 Linux 上还会尊重容器或 cgroup 的内存上限（如 CI runner 或配置了 `MemoryMax` 的 systemd scope）：可用内存不会超过
配额剩余空间。否则，每个 CPU 核心同时运行一个带完整调试信息的链接器，在测试开始前就会耗尽内存。GPU 测试覆盖范围不受影响。
显式设置 `CARGO_PROFILE_DEV_DEBUG`、`CARGO_BUILD_JOBS`、`RUST_TEST_THREADS` 和 `NEXTEST_TEST_THREADS` 可覆盖这些默认值。
测试默认使用 `cargo test`；设置 `LIGHTCRAFT_NEXTEST=1` 可切换为 [cargo-nextest](https://nexte.st)（每个测试单独起进程，
在本项目中因需重复生成演示场景而偏慢）。普通开发命令仍保持各自原有设置。

若只需运行测试而不执行 `ci` 的其他步骤，请使用 `cargo xtask test` 而非 `cargo test --workspace`：后者会为每个测试二进制按
CPU 核心数全并发运行（16 核机器仅 UI 测试就可能 OOM），且不遵守 CI 并发锁。`cargo xtask test` 沿用 `ci` 的资源上限与锁机制，
一次性构建所有测试目标（与 `ci` 共享同一构建产物，互不重复编译），并运行全部或 `-p PKG` 指定的测试二进制，将 `--` 后的参数
透传给测试运行器（如 `cargo xtask test -p lightcraft-ui-egui -- i18n::`）。默认遇到首个失败的二进制即停止；添加 `--keep-going`
则会跑完全部并列出所有失败项（与 `ci` 行为一致）。`--doc` 可附带文档测试；`LIGHTCRAFT_NEXTEST=1` 同样适用，此时
`--test-threads N` 与 `--nocapture` 会转为 nextest 自身参数，`--` 后仅允许过滤词、`--exact`、`--skip`、`--ignored` 和 `--include-ignored`。

**内存受限机器上的 release 构建：** [#1196](https://github.com/storytold/lightcraft/issues/1196)
报告在 16 GB 内存的 Arch/AUR 机器上，同时构建桌面应用与 CLI 且启用完整调试信息、ThinLTO 和单代码生成单元时，
链接阶段因内存不足（OOM）被终止。上述 CI 默认设置不适用于普通的 `cargo build --release`。建议先使用单任务构建；
内存充裕时可尝试两个任务：

```sh
CARGO_BUILD_JOBS=1 cargo build --release -p lightcraft -p lightcraft-cli
# 或者：CARGO_BUILD_JOBS=2 cargo build --release -p lightcraft -p lightcraft-cli
```

如果打包环境开启了完整调试信息或高内存占用的 LTO 配置，可使用仅对当前命令生效的环境变量覆盖，以降低源码构建的内存需求：

```sh
CARGO_BUILD_JOBS=1 CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 cargo build --release -p lightcraft -p lightcraft-cli
```

这些 POSIX shell 赋值仅影响当前命令，不会修改全局 Cargo 配置或仓库的 release 配置。关闭 LTO 可能会影响性能与二进制体积；
关闭调试信息会减少可用的调试细节。此建议仅供参考，不能保证在任意机器上都具备足够内存。下游打包维护者应串行构建大型二进制，
避免在低内存构建机上同时开启完整调试信息、LTO 与单个代码生成单元。若 PKGBUILD 内部自行导出了 profile 设置，可能会覆盖外部传入的
环境变量；请在本地调整打包脚本或联系维护者，不要假定仅在 `makepkg` 前加环境变量就会生效。

**Linux/Arch 构建排障：ThinLTO 阶段 rustc 触发 SIGILL。**
在 [#2811](https://github.com/storytold/lightcraft/issues/2811) 中，报告者的 Arch Linux x86_64
机器配备 AMD Ryzen 9 7900X3D 与 64 GB RAM，在 rustc 1.99.0 / LLVM 23.1.1、AUR `lightcraft` `0.7.1-1` 与 `0.13.0-1`、
`RUSTFLAGS="-C opt-level=3 -C target-cpu=native"` 以及 release 配置 `opt-level=3`、`lto=thin`、`codegen-units=1` 下，
执行 `cargo build --frozen --release` 编译至可执行 crate 时，rustc 因信号 4（`SIGILL` / `ILL_ILLOPN`）崩溃。
核心转储指向 LLVM 的 SelectionDAG / vector-combine 优化路径，具体编译器根因尚未定位。这并不意味着所有同配置硬件或工具链都会出错，
也与上文 [#1196](https://github.com/storytold/lightcraft/issues/1196) 的 16 GB OOM 故障表现不同，目前没有证据表明二者同源。

直接使用 Cargo 从源码构建时，等价的单条命令 LTO 覆盖写法为：

```sh
CARGO_PROFILE_RELEASE_LTO=off cargo build --frozen --release
```

报告者 @rwarmstr 验证有效的规避方案是：在 **AUR PKGBUILD 的 `_srcenv()` 函数内** 导出
`CARGO_PROFILE_RELEASE_LTO=off` 后重新构建上述两个版本，无需修改 `RUSTFLAGS`。报告者仅测试了 AUR 打包配方，
未单独验证上方的直接 Cargo 命令。仅在 `makepkg` 前添加环境变量可能被 PKGBUILD 自身的 export 覆盖，打包配方需保留或直接设置该变量。
AUR 的 `!lto` 选项行为在 [#2813](https://github.com/storytold/lightcraft/issues/2813) 中单独跟踪。

[Cargo 的 LTO 文档](https://doc.rust-lang.org/cargo/reference/profiles.html#lto) 区分了 `false` 与 `off`：
`false` 仍可能在代码生成单元之间执行 thin local LTO（除非 `codegen-units=1` 或 `opt-level=0`），而 `off` 会显式禁用 LTO。
上方的低内存构建方案保持不变。该规避措施仅适用于受影响的构建环境，并非新的默认建议；禁用 LTO 可能改变性能、体积与构建行为。

依赖 GPU、测试语料库、craft-fonts 字体或 AI 模型的测试在缺少相应环境时会直接通过而不执行断言（libtest 本身没有“已跳过”状态），
因此 `cargo xtask ci` 会专门记录并汇总它们：测试通过 `lightcraft_testkit::skip!` 标记跳过原因，运行结束后会报告当前机器环境
（操作系统、CPU、内存、各后端 GPU 适配器、语料库、字体）以及按原因分类的所有跳过项，并生成 `target/ci/report.json` 与可直接粘贴到
PR 的 `target/ci/summary.md`（加 `--summary-md` 可直接打印）；加 `--hardware` 会在所有具备硬件适配器的后端上运行 GPU 测试。
所有数据均不会上传。

**中文与日文界面文字**依赖共享字体仓库，属于可选构建输入（所有官方发布版均已内嵌）：

```sh
git clone https://github.com/storytold/craft-fonts ../craft-fonts
CRAFT_FONTS_DIR=../craft-fonts cargo run --release -p lightcraft
```

不指定该路径时，LightCraft 仍可照常构建和运行，仅中文与日文文字缺少字形。字体文件绝不提交到本仓库——字体收录说明见
[craft-fonts README](https://github.com/storytold/craft-fonts#readme)。

**界面语言：** **设置 → 常规 → 语言**（English、简体中文、繁體中文（台灣）、日本語、Português (Brasil)、Español、Deutsch、Русский、Français、Українська、Polski、Čeština、Italiano、ქართული、Svenska、Suomi、Bahasa Indonesia、Tiếng Việt）；切换立即生效并持久保存。详见 [docs/localization.md](docs/localization.md)。

**日志：** 桌面应用会将日志输出到标准错误，并写入设置目录下的 `logs/lightcraft.log`
（Linux 为 `$XDG_CONFIG_HOME/lightcraft/logs/`，默认 `~/.config/lightcraft/logs/`；macOS 为
`~/Library/Application Support/LightCraft/logs/`；Windows 为 `%APPDATA%\LightCraft\logs\`），绝不写入图库。
**便携模式：** 在可执行文件同级目录放置名为 `portable.txt`（或 `LightCraft.portable`）的文件，即可将设置目录移至旁边的 `LightCraftData`。
从桌面菜单或 Dock 启动时没有终端窗口，提交错误报告时请附上该日志文件（可通过 **帮助 → 打开日志文件夹** 在文件管理器中快速定位）。
每次启动都会将上次日志轮转为 `lightcraft.1.log`，再上一次为 `lightcraft.2.log`，确保崩溃那次的日志在下一次启动后依然保留；
单个文件上限为 16 MiB，`--version` 与 `--help` 不写日志，设置 `LIGHTCRAFT_NO_PREFS` 时仅输出到标准错误。
默认情况下，LightCraft 自身 crate 记录 `info` 级别，其余依赖仅记录 `warn`。`LIGHTCRAFT_LOG=info` 或 `debug` 行为不变
（LightCraft 自身 crate 使用指定级别，其余仅记警告和错误；其他值则仅记警告和错误），且优先级高于 `RUST_LOG`；若未设置 `LIGHTCRAFT_LOG`，
`RUST_LOG` 可按 env_logger 风格替换默认过滤规则，如 `RUST_LOG=debug` 或 `RUST_LOG=warn,lightcraft_pipeline=trace`
（以 `*` 结尾的指令匹配所有同前缀目标，如 `lightcraft*=debug`）。panic 信息也会记录于此，并写入设置目录下的 `lightcraft-panics.log`；
使用 `--memory` 或 `LIGHTCRAFT_NO_PREFS` 时仅输出到标准错误。日志实现位于 `apps/lightcraft/src/logging.rs`。

网页版构建需要 `wasm32-unknown-unknown` 目标和对应版本的 `wasm-bindgen` CLI（`cargo xtask web` 会打印精确的安装命令）；详见 [docs/web.md](docs/web.md)。

**Nix** 可构建桌面应用与 `lightcraft-cli`（Nix 构建始终包含 craft-fonts 输入，因此中日文字形齐全）：

```sh
nix run github:storytold/lightcraft                    # 桌面应用
nix build github:storytold/lightcraft                  # → ./result/bin/{lightcraft,lightcraft-cli}
nix develop github:storytold/lightcraft                # Rust 工具链 + 原生依赖 + 字体
```

在 NixOS 上通过 `cargo` 本地构建运行时，请先进入 `nix develop`：在其外部应用无法找到 `libvulkan.so.1`，会检测不到 GPU
而回退至慢得多的 CPU 渲染（启动时会提示一次）。`nix run` 与 `nix build` 已自动配置好库路径。

在 flake 配置中（NixOS、home-manager、nix-darwin）：

```nix
# flake.nix
inputs.lightcraft.url = "github:storytold/lightcraft";
# 可选：使用你自己的 nixpkgs，而非 LightCraft 锁定的版本
# inputs.lightcraft.inputs.nixpkgs.follows = "nixpkgs";

# 然后在 NixOS 或 home-manager 模块中（`inputs` 在作用域内）：
nixpkgs.overlays = [ inputs.lightcraft.overlays.default ];   # 提供 `pkgs.lightcraft`
environment.systemPackages = [ pkgs.lightcraft ];           # home-manager：home.packages = [ pkgs.lightcraft ];
```

`nix build` 会安装与 .deb/.rpm 相同的 desktop 文件、hicolor 图标与 AppStream 元数据，并在检查阶段运行
`cargo test --workspace`（可通过 `pkgs.lightcraft.overrideAttrs { doCheck = false; }` 跳过）。

**常用快捷键：** <kbd>G</kbd> 网格 · <kbd>D</kbd> 放大视图 · <kbd>E</kbd> 编辑 · <kbd>C</kbd> 裁剪 · <kbd>M</kbd> 蒙版 ·
<kbd>Shift</kbd>+<kbd>P</kbd> 预设 · <kbd>\\</kbd> 原图 · <kbd>Y</kbd> 修改前后 · <kbd>Z</kbd> 缩放 ·
<kbd>J</kbd> 溢出警告 · <kbd>⌘Z</kbd> 撤销 · <kbd>⌘/</kbd> 全部快捷键。

## How it's built

采用引擎优先的 Cargo 工作区架构，由职责清晰、经过充分测试的小型 crate 组成，并强制校验分层依赖（`cargo xtask layers`）：
`geom`、`color`、`raster`、`tiff` → `raw`、`codecs`、`meta`、`develop` → `pipeline` → `catalog` → `engine` → `ui-egui`。
egui 前端是完全可替换的独立 crate；其下各层对 UI 一无所知。`mcp` 及各应用程序（`lightcraft`、`lightcraft-cli`）均构建于 `engine` 之上。

## Contributing

人类开发者与 AI 智能体遵循相同规范，请先阅读 [AGENTS.md](AGENTS.md)。核心原则如下：

- **净室实现。** 绝不逆向阅读专有软件二进制文件或 GPL 许可的 RAW / 图像代码（darktable、RawTherapee、LibRaw、rawspeed、dcraw……）；
  仅依据公开规范与黑盒观察开展开发。
- **严禁使用专有资源：** 不得使用商业软件的图标、截图、预设、配置文件、LUT 或字体。仓库中的所有图像、图标和字体均为原创、
  公有领域、知识共享、OFL 或宽松开源许可，且在同一提交中登记至 [assets/ATTRIBUTION.md](assets/ATTRIBUTION.md)。
  新增字体请提交至 [storytold/craft-fonts](https://github.com/storytold/craft-fonts)，切勿提交到本仓库。
- 包括改动不同 crate 所需执行的检查在内的全部共享规范，均载于 [AGENTS.md](AGENTS.md)。
- **绝不崩溃。** 非测试代码一律返回错误而非 panic：禁用 `unwrap()`、`expect()`、`panic!` 或 `unsafe`
  （`crates/sysmem` 与 `crates/wincolor` 除外），所有来自外部输入的索引均须做边界检查，且每个崩溃修复都须附带回归测试。
  详见 [AGENTS.md](AGENTS.md)（规则 13 与 29）。

有疑问、想法，或想先讨论某个 bug？欢迎来 [Discord](https://discord.gg/artcraft) 交流。

<br>

## Downloads

**第一次使用 LightCraft？** 直接从 [getartcraft.com 的 LightCraft 页面](https://getartcraft.com/apps/lightcraft)下载是最便捷的安装方式。

**需要特定构建或安装包格式？** 前往 [最新发布](https://github.com/storytold/lightcraft/releases/latest)查看可用下载。部分版本仅提供 macOS 通用构建。更早的历史版本及发行说明见[全部发布](https://github.com/storytold/lightcraft/releases)。文件名中的 `<ver>` 为版本号，`SHA256SUMS.txt` 列出了所有文件的校验和。

在 macOS 或 Linux 上也可以通过 **[Homebrew](https://brew.sh)** 安装，并随 `brew upgrade` 保持最新：

```sh
brew install --cask lightcraft    # 桌面应用
brew install lightcraft-cli       # 命令行工具
```

### Windows

| 构建 | 安装程序 | 便携版 |
|---|---|---|
| x64（64 位 Intel/AMD） | `lightcraft-<ver>-windows-x64.msi` | `lightcraft-<ver>-windows-x64-portable.zip` |
| arm64（骁龙及其他 ARM PC） | `lightcraft-<ver>-windows-arm64.msi` | `lightcraft-<ver>-windows-arm64-portable.zip` |
| x86（32 位） | `lightcraft-<ver>-windows-x86.msi` | `lightcraft-<ver>-windows-x86-portable.zip` |

安装程序与可执行文件均已完成代码签名。安装时会询问安装范围与路径（默认仅为当前用户安装到
`%LOCALAPPDATA%\Programs\ArtCraft\LightCraft`；选择“这台计算机上的所有人”则安装到
`C:\Program Files\ArtCraft\LightCraft`，32 位版本为 `Program Files (x86)`；后续升级会保留你选择的目录），
安装完成页可确认安装结果并勾选立即启动。无人值守安装示例：`msiexec /i lightcraft-<ver>-windows-x64.msi /qn INSTALLFOLDER="D:\Apps\LightCraft\"`。
静默安装默认仅为当前用户安装。`INSTALLFOLDER` 仅指定安装目录，不决定安装范围；如需为所有用户安装，请在管理员终端或部署工具中附加 `ALLUSERS=1`。

**更新或卸载时提示寻找旧版 `.msi`，或报错 1612 / 1714？** Windows 卸载旧版本时依赖本地缓存的该版本安装包；若缓存丢失，
系统会要求提供原始文件并中止（更新时则会以错误 1603 结束）。请从[全部发布](https://github.com/storytold/lightcraft/releases)
下载当前已安装对应版本与架构的 MSI，运行 `msiexec /fv "<该 .msi 的路径>" /qb+ /norestart` 并在弹窗时批准权限请求，
以恢复本地缓存，然后再重试更新或卸载。直接双击 MSI 或选择“修复”/“卸载”可能依然失败。错误 1603 也可能由其他原因引起；
若上述步骤无效，请附带完整错误信息提交 issue。

### macOS

`universal` 通用版可同时运行于 Apple 芯片与 Intel Mac。部分同时发布原生架构构建的版本会使用 `aarch64`（Apple 芯片）或 `x86_64`（Intel）替代文件名中的 `<arch>`。

| 构建 | 文件 | 说明 |
|---|---|---|
| 桌面应用，通用（Apple 芯片 + Intel） | `lightcraft-<ver>-macos-universal.dmg` | 已签名并公证 |
| 命令行工具，通用 | `lightcraft-cli-<ver>-macos-universal.zip` | 已签名并公证 |
| 桌面应用，Apple 芯片或 Intel | `lightcraft-<ver>-macos-<arch>.dmg` | 已签名并公证 |
| 命令行工具，Apple 芯片或 Intel | `lightcraft-cli-<ver>-macos-<arch>.zip` | 已签名并公证 |

### Linux

| 格式 | x86_64 | aarch64 (ARM64) | 说明 |
|---|---|---|---|
| AppImage | `lightcraft-<ver>-linux-x86_64.AppImage` | `lightcraft-<ver>-linux-aarch64.AppImage` | 便携免安装；可通过 [AppImageUpdate](https://github.com/AppImageCommunity/AppImageUpdate)（`.zsync` 文件）增量更新 |
| Flatpak | `lightcraft-<ver>-linux-x86_64.flatpak` | `lightcraft-<ver>-linux-aarch64.flatpak` | 沙箱运行；`flatpak install --user <file>` |
| Debian/Ubuntu | `lightcraft-<ver>-linux-x86_64.deb` | `lightcraft-<ver>-linux-aarch64.deb` | |
| Fedora/RHEL/openSUSE | `lightcraft-<ver>-linux-x86_64.rpm` | `lightcraft-<ver>-linux-aarch64.rpm` | |
| 压缩包 | `lightcraft-<ver>-linux-x86_64.tar.gz` | `lightcraft-<ver>-linux-aarch64.tar.gz` | 解压即用 |

若要在 x86_64 或 aarch64 上进行无界面安装，仅需从发布压缩包中解压 CLI 即可。压缩包依赖系统基础库；
在 glibc 2.35 及以上的精简版 Debian 或 Ubuntu 系统上，请以 root 身份依次执行 `apt-get update` 和
`apt-get install libc6 libgcc-s1` 安装运行库（普通用户请在命令前加 `sudo`）。

将 `package` 设为不含 `.tar.gz` 后缀的归档名称（请按需替换版本号与架构）：

```sh
package=lightcraft-0.22.0-linux-x86_64
tar -xzf "$package.tar.gz" "$package/bin/lightcraft-cli"
"$package/bin/lightcraft-cli" commands
```

该二进制仅直接链接 glibc（2.35 及以上）与 libgcc_s；窗口与 GPU 相关库仅在实际使用时按需动态加载。

RISC-V (riscv64)：仅提供 `lightcraft-<ver>-linux-riscv64.tar.gz` 压缩包（需 glibc 2.39 及以上，如 Ubuntu 24.04+）。

在 Wayland 桌面上，LightCraft 在 XWayland 可用时默认通过 XWayland 运行，因为目前仅 X11 支持窗口级文件拖放；
设置 `LIGHTCRAFT_WAYLAND=1` 可启用原生 Wayland（分数缩放更清晰，但暂不支持拖放）。无法连接 X 服务器时，
LightCraft 也会自动使用原生 Wayland。

### FreeBSD

当前预构建的 FreeBSD 发布包要求 FreeBSD 15.1 或更高版本。它们基于共享的 FreeBSD 15.1-STABLE 目标构建，不支持更早的 FreeBSD 版本。

| 构建 | 文件 |
|---|---|
| x86_64 | `lightcraft-<ver>-freebsd-x86_64.tar.gz` |
| aarch64 (ARM64) | `lightcraft-<ver>-freebsd-aarch64.tar.gz` |

### 网页版（WebAssembly）

| 构建 | 文件 | 说明 |
|---|---|---|
| 静态站点 | `lightcraft-web-<ver>.zip` | 在现代浏览器中运行；可部署到任意静态服务器 |

<br>

## The Crafting Apps

LightCraft 是 **Crafting Apps** 系列成员之一：由 [ArtCraft](https://getartcraft.com/) 团队打造的免费开源创意工具，
每一款均使用 Rust 从零编写，每一款都可独立使用。

| | 应用 | 用途 | 代码 | 了解更多 |
|:-:|---|---|---|---|
| <img src="https://raw.githubusercontent.com/storytold/photocraft/main/assets/app-icon/hicolor/64x64/apps/ai.storyteller.photocraft.png" alt="" width="32" height="32"> | **PhotoCraft** | 图像编辑：图层、蒙版、文字与真正的 PSD 文件 | [GitHub](https://github.com/storytold/photocraft) | [网站](https://getartcraft.com/apps/photocraft) |
| <img src="https://raw.githubusercontent.com/storytold/vectorcraft/main/assets/app-icon/hicolor/64x64/apps/ai.storyteller.vectorcraft.png" alt="" width="32" height="32"> | **VectorCraft** | 矢量插画 | [GitHub](https://github.com/storytold/vectorcraft) | [网站](https://getartcraft.com/apps/vectorcraft) |
| <img src="https://raw.githubusercontent.com/storytold/filmcraft/main/assets/app-icon/hicolor/64x64/apps/ai.storyteller.filmcraft.png" alt="" width="32" height="32"> | **FilmCraft** | 视频剪辑、调色与音频 | [GitHub](https://github.com/storytold/filmcraft) | [网站](https://getartcraft.com/apps/filmcraft) |
| <img src="https://raw.githubusercontent.com/storytold/lightcraft/main/assets/app-icon/hicolor/64x64/apps/ai.storyteller.lightcraft.png" alt="" width="32" height="32"> | **LightCraft** | **照片图库与 RAW 后期处理 · 当前项目** | [GitHub](https://github.com/storytold/lightcraft) | [网站](https://getartcraft.com/apps/lightcraft) |
| <img src="https://raw.githubusercontent.com/storytold/pdfcraft/main/assets/app-icon/hicolor/64x64/apps/ai.storyteller.pdfcraft.png" alt="" width="32" height="32"> | **PdfCraft** | 阅读、整理与保护 PDF | [GitHub](https://github.com/storytold/pdfcraft) | [网站](https://getartcraft.com/apps/pdfcraft) |
| <img src="https://raw.githubusercontent.com/storytold/effectcraft/main/assets/app-icon/hicolor/64x64/apps/ai.storyteller.effectcraft.png" alt="" width="32" height="32"> | **EffectCraft** | 动态图形与视觉特效 | [GitHub](https://github.com/storytold/effectcraft) | [网站](https://getartcraft.com/apps/effectcraft) |
| <img src="https://raw.githubusercontent.com/storytold/designcraft/main/assets/app-icon/hicolor/64x64/apps/ai.storyteller.designcraft.png" alt="" width="32" height="32"> | **DesignCraft** | 页面排版与出版 | [GitHub](https://github.com/storytold/designcraft) | [网站](https://getartcraft.com/apps/designcraft) |
| <img src="https://raw.githubusercontent.com/storytold/figcraft/main/assets/app-icon/hicolor/64x64/apps/ai.storyteller.figcraft.png" alt="" width="32" height="32"> | **FigCraft** | 界面设计与原型制作 | [GitHub](https://github.com/storytold/figcraft) | [网站](https://getartcraft.com/apps/figcraft) |
| <img src="https://raw.githubusercontent.com/storytold/wordcraft/main/assets/app-icon/hicolor/64x64/apps/ai.storyteller.wordcraft.png" alt="" width="32" height="32"> | **WordCraft** | 文字处理与文档编辑 | [GitHub](https://github.com/storytold/wordcraft) | [网站](https://getartcraft.com/apps/wordcraft) |
| <img src="https://raw.githubusercontent.com/storytold/soundcraft/main/assets/app-icon/hicolor/64x64/apps/ai.storyteller.soundcraft.png" alt="" width="32" height="32"> | **SoundCraft** | 录音与音频编辑 | [GitHub](https://github.com/storytold/soundcraft) | [网站](https://getartcraft.com/apps/soundcraft) |
| <img src="https://raw.githubusercontent.com/storytold/deckcraft/main/assets/app-icon/hicolor/64x64/apps/ai.storyteller.deckcraft.png" alt="" width="32" height="32"> | **DeckCraft** | 演示文稿与幻灯片 | [GitHub](https://github.com/storytold/deckcraft) | [网站](https://getartcraft.com/apps/deckcraft) |
| <img src="https://raw.githubusercontent.com/storytold/cadcraft/main/assets/app-icon/hicolor/64x64/apps/ai.storyteller.cadcraft.png" alt="" width="32" height="32"> | **CADCraft** | 计算机辅助设计 | [GitHub](https://github.com/storytold/cadcraft) | [网站](https://getartcraft.com/apps/cadcraft) |
| <img src="https://raw.githubusercontent.com/storytold/gridcraft/main/assets/app-icon/hicolor/64x64/apps/ai.storyteller.gridcraft.png" alt="" width="32" height="32"> | **GridCraft** | 电子表格与数据处理 | [GitHub](https://github.com/storytold/gridcraft) | [网站](https://getartcraft.com/apps/gridcraft) |
| <img src="https://raw.githubusercontent.com/storytold/texturecraft/main/assets/app-icon/hicolor/64x64/apps/ai.storyteller.texturecraft.png" alt="" width="32" height="32"> | **TextureCraft** | 3D 纹理绘制 | [GitHub](https://github.com/storytold/texturecraft) | [网站](https://getartcraft.com/apps/texturecraft) |
| <img src="https://raw.githubusercontent.com/storytold/craft-anything/main/assets/app-icon/hicolor/64x64/apps/ai.storyteller.craft-anything.png" alt="" width="32" height="32"> | **Craft Anything** | 洞察任意软件的原理，亲手构建属于自己的版本 | [GitHub](https://github.com/storytold/craft-anything) | [网站](https://getartcraft.com/apps/craft-anything) |
| <img src="https://raw.githubusercontent.com/tangency-labs/solidcraft/main/assets/icons/app/linux/exports/hicolor/64x64/apps/io.tangencylabs.solidcraft.png" alt="" width="32" height="32"> | **SolidCraft** | Tangency Labs 打造的参数化 3D CAD（社区应用） | [GitHub](https://github.com/tangency-labs/solidcraft) | |
| <img src="https://raw.githubusercontent.com/storytold/anicraft/main/assets/app-icon/hicolor/64x64/apps/ai.storyteller.anicraft.png" alt="" width="32" height="32"> | **AniCraft** | 2D 矢量动画 | [GitHub: AniCraft](https://github.com/storytold/anicraft) | [网站](https://getartcraft.com/apps/anicraft) |
|  | **ArtCraft** | AI 辅助图像与视频创作 | [GitHub: ArtCraft](https://github.com/storytold/artcraft) | [网站](https://getartcraft.com/) |
| <img src="https://raw.githubusercontent.com/storytold/craft-launcher/main/assets/app-icon/hicolor/64x64/apps/ai.storyteller.artcraft-launcher.png" alt="" width="32" height="32"> | **ArtCraft Launcher** | 发现与安装 Craft 系列应用 | [GitHub: ArtCraft Launcher](https://github.com/storytold/craft-launcher) | [发布页](https://github.com/storytold/craft-launcher/releases) |
| <img src="https://raw.githubusercontent.com/storytold/fontcraft/main/assets/app-icon/hicolor/64x64/apps/ai.storyteller.fontcraft.png" alt="" width="32" height="32"> | **FontCraft** | 浏览、对比与管理字体 | [GitHub: FontCraft](https://github.com/storytold/fontcraft) |  |
| <img src="https://raw.githubusercontent.com/storytold/loopcraft/main/assets/app-icon/hicolor/64x64/apps/ai.storyteller.loopcraft.png" alt="" width="32" height="32"> | **LoopCraft** | 节奏、旋律与编曲 | [GitHub: LoopCraft](https://github.com/storytold/loopcraft) |  |
| <img src="https://raw.githubusercontent.com/storytold/materialcraft/main/assets/app-icon/hicolor/64x64/apps/ai.storyteller.materialcraft.png" alt="" width="32" height="32"> | **MaterialCraft** | 程序化材质 | [GitHub: MaterialCraft](https://github.com/storytold/materialcraft) | [网站](https://getartcraft.com/apps/materialcraft) |
| <img src="https://raw.githubusercontent.com/storytold/stencilcraft/main/assets/app-icon/hicolor/64x64/apps/ai.storyteller.stencilcraft.png" alt="" width="32" height="32"> | **StencilCraft** | 镂空模板设计与切割准备 | [GitHub: StencilCraft](https://github.com/storytold/stencilcraft) |  |

以及 [**ArtCraft**](https://getartcraft.com/) 本身——我们为追求真正掌控力的创作者打造的 AI 图像与视频工作室。

<br>

<p align="center">
  <a href="https://discord.gg/artcraft"><img alt="Join the ArtCraft community on Discord" src="https://img.shields.io/badge/Join%20us%20on%20Discord-5865F2?style=for-the-badge&logo=discord&logoColor=white" height="40"></a>
</p>

<h3 align="center">来和我们一起创作吧</h3>

<p align="center">
  我们的 Discord 汇聚了形形色色的创作者：绘画的、摄影的、做插画的、剪片的、排版的，
  也有仍在探索自己热爱的方向的伙伴。欢迎分享你的作品、寻求帮助、反馈问题，
  或者告诉我们你希望这些工具还能做到什么。无论你使用哪种媒介，无论你刚刚起步还是深耕多年，这里都欢迎你。
</p>

<p align="center">
  <a href="https://discord.gg/artcraft"><b>discord.gg/artcraft</b></a> ·
  <a href="https://getartcraft.com/">getartcraft.com</a> ·
  <a href="https://getartcraft.com/apps">The Crafting Apps</a> ·
  <a href="https://getartcraft.com/apps/lightcraft">LightCraft</a>
</p>

<br>

## License and credits

LightCraft 采用 [MIT](LICENSE-MIT) 或 [Apache-2.0](LICENSE-APACHE) 双许可，可任选其一。
Copyright (c) 2026 ArtCraft Team and the LightCraft contributors. 必需的声明见 [NOTICE](NOTICE)。

随附的字体、图标、图像及其他资源保留各自的开放许可；每一项均在
[assets/ATTRIBUTION.md](assets/ATTRIBUTION.md) 中列出了作者、来源与许可协议。

示例照片为通过 Wikimedia Commons 使用的公有领域作品：安塞尔·亚当斯，*《特顿山脉与蛇河》*
（1942，美国国家档案馆）；多萝西娅·兰格，*《移民母亲》*（1936，美国国会图书馆）；比尔·安德斯 / NASA，
*《地出》*（1968）；NASA，*《蓝色弹珠》*（1972）。演示图库由 LightCraft 程序生成。界面字体：
Inter（SIL OFL 1.1）。使用 [craft-fonts](https://github.com/storytold/craft-fonts) 构建的版本（所有官方发布版）
还会内嵌其中日文字体（Noto Sans CJK SC、BIZ UDPGothic、BIZ UDMincho、Shippori Mincho；SIL OFL 1.1），详见其
[ATTRIBUTION.md](https://github.com/storytold/craft-fonts/blob/main/ATTRIBUTION.md)。所有图标均为原创。

[`docs/brand/`](docs/brand/) 中的 ArtCraft 名称、字标和标志为 ArtCraft 团队的商标，不在本开源许可范围内。
仅可按 [`docs/brand/LICENSE-brand.txt`](docs/brand/LICENSE-brand.txt) 的约定，在未作修改的前提下作为本仓库及
LightCraft 的组成部分使用。分支与修改版本必须移除这些标识。

<p align="center">
  <a href="https://getartcraft.com/"><img alt="ArtCraft" src="docs/brand/artcraft-mark.svg" width="28"></a><br>
  <sub>由 <a href="https://getartcraft.com/">ArtCraft</a> 团队与社区共同打造。</sub>
</p>

## Star history

[![Star History Chart](https://api.star-history.com/svg?repos=storytold/lightcraft&type=Date&legend=top-left)](https://www.star-history.com/?repos=storytold%2Flightcraft&type=date&legend=top-left)

图库、工具和预设面板支持重新分组、拆分、在应用窗口内浮动、关闭与重新打开。工具面板会保留当前的编辑 / 裁剪 / 蒙版模式；照片视图与胶片窗格始终保持联动。将面板标题栏拖动到目标边缘或其他面板标题栏即可调整布局；右键菜单提供“浮动面板”、“移动到分组”和“关闭面板”。原有的面板切换快捷键会在上次保存的位置重新打开面板；“重置面板布局”可恢复默认布局。浮动面板始终保持在当前应用窗口范围内。

**信息 → 填写当前视图** 可为当前视图中带 GPS 信息的照片补全缺失地名。详见[位置填充说明](docs/location-filling.md)。
