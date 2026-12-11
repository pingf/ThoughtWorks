

- references 下是参考目录,只是用来参考,不要直接改写, 除非我明确指定
- 参考docs/archs 下的架构文档分析
- src 是你要真实写代码的目录
- 要使用tauri最新版来构建跨平台多端应用
- 内部可能用到构建独立服务的如果需要用框架使用salvo
- 前端使用react配合dishui库构建,优先使用在线版本的dishui, 如果组件不满足,尝试先在references_can_update/dishui 下(这是个软连接)修改补全,然后提示我手动发布更新,再手动手续src下的调整
- 整体审美需要优雅大气
- 需要3D相关可以使用Three.js
- 需要3D物理引擎使用rapier.js
