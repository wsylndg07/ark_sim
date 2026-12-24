# 高保真极速《明日方舟》战斗仿真引擎技术设计文档 (`ark_sim`)

> [!NOTE]
> 本文档定义一套面向 AI 自主调用的**纯仿真引擎核心**技术规范。引擎本身不内置 AI 策略或启发式搜索逻辑，专注于提供**极速吞吐、30Hz 帧级高保真、比特级确定性、微秒级快照回滚**以及极简正交的编程接口，由外部 AI 自主决定搜索、迭代与验证策略。

---

## 1. 设计目标与非目标

### 1.1 核心目标
| 维度       | 指标 / 要求                                                                                |
| :------- | :------------------------------------------------------------------------------------- |
| **仿真吞吐** | 单局 10,000 逻辑帧（约 5.5 分钟实战）单核耗时 **< 1 ms**；多核并行（`run_batch`）达到 **数千~上万局/秒**              |
| **时间精度** | 严格 **30Hz 固定逻辑帧**（$\Delta t = \frac{1}{30}\text{ s}$），完整实现攻速帧对齐、抬手前摇/后摇打断、技力/技能持续时间帧结算 |
| **确定性**  | 相同输入序列 + 相同 `seed` 下 **100% 比特级复现**，无多线程竞争或浮点非确定性                                      |
| **状态回滚** | 整局 `WorldState` 扁平连续存储（约 32~64 KB），支持微秒级 `snapshot()` / `restore()`                    |
| **真机对齐** | 关键战斗指标（费用、击杀帧、暴毙帧、攻击刀数）通过真机录屏对账集控制在 **0~1 帧误差内**                                       |
| **生态衔接** | 提供 **PyO3 原生 Python 扩展** + **轻量 CLI**，并附带独立模块将帧轴导出为 MAA Copilot JSON                   |

### 1.2 明确非目标
- **不做前端图形渲染**（无头 Headless 内核；调试可视化仅通过离线导出事件流或外部脚本完成）。
- **不追求初期 100% 全干员全机制覆盖**（采用内核稳定 + 干员/敌人机制按需静态注册的渐进模式）。
- **不在内核中硬编码 AI 推理逻辑**（不内置 MCTS、RL 或 LLM Prompt 封装）。

---

## 2. 总体系统架构

```mermaid
flowchart TD
    subgraph DataLayer["1. 可插拔数据层 (解耦数据源，支持爬虫/热加载)"]
        Ext["外部来源 (自写爬虫 / 解包站 / 手工JSON)"]
        Adapter["外部格式适配器 (Python/脚本)"]
        Pack["标准 DataPack 协议 (Stage/Operator/Enemy JSON)"]
        DB["GameDatabase (只读 Arc + 支持增量热注册与距离场缓存)"]
        Ext --> Adapter --> Pack --> DB
    end

    subgraph CoreEngine["2. Rust 无头仿真内核 (ark_sim_core)"]
        WS["WorldState (扁平定长内存，可 Copy/Clone)"]
        Tick["30Hz 固定结算管线 (7 Phases)"]
        Align["UnityF32 帧对齐与攻击三阶段状态机"]
        Eff["声明式 EffectSpec 解释器 (零重编热加载)"]
        Hooks["静态分派行为插件 (BehaviorId 特殊机制)"]
        RNG["确定性 PRNG (xoshiro256++)"]
        DB -.只读引用.-> Tick
        WS <--> Tick
        Tick <--> Align
        Tick <--> Eff
        Tick <--> Hooks
        Tick <--> RNG
    end

    subgraph InterfaceLayer["3. 极简原生接口层"]
        Py["PyO3 Python 扩展 (import ark_sim)"]
        CLI["薄 CLI (JSON / JSONL 管道)"]
        Batch["Rayon 多核并行回放器"]
        MAA["MAA Copilot 导出器 (ResetStopwatch / BulletTime)"]
    end

    subgraph VerifyLayer["4. 真机对账回归体系"]
        Replay["真机录屏对账集 (replays/*.json)"]
        Diff["Differential Tester (cargo test)"]
        Replay --> Diff
        CoreEngine --> Diff
    end

    CoreEngine --> Py
    CoreEngine --> CLI
    CoreEngine --> Batch
    CoreEngine --> MAA
```

---

## 3. 可插拔数据包协议（`DataPack`）与双层机制

> [!IMPORTANT]
> 仿真内核 `ark_core` **不绑定任何特定外部解包站或网页结构**（如 PRTS Wiki、`ArknightsGameData` 等）。外部爬虫或解析脚本只需将数据转换为引擎定义的**标准 `DataPack` 契约**，即可即插即用、热加载、无需重新编译 Rust 内核。

### 3.1 标准 `DataPack` 数据契约（爬虫输出目标）
数据包按目录或单对象 JSON/MessagePack 组织，分为 3 类独立实体，均支持字段级覆盖（例如单独覆盖某干员的实测前摇帧）：

```text
packs/
├── stages/<stage_id>.json        # 关卡：地图网格、路径点、波次表、初始费用/生命、全局常数
├── operators/<op_id>.json        # 干员：面板、射程偏移、前摇/后摇/弹道、技能参数与 EffectSpec
├── enemies/<enemy_id>.json       # 敌人：面板、移速、重量、前摇/后摇、特性标签与 EffectSpec
└── overrides/*.json              # 可选实测补丁（按 id 局部覆盖前摇帧/弹道速等校准参数）
```

**干员数据包（`OperatorPack`）示例**：
```json
{
  "id": "char_4064_mlynar",
  "name": "玛恩纳",
  "profession": "guard",
  "stats": {
    "max_hp": 3726, "atk": 385, "def": 502, "res": 15.0,
    "base_interval": 1.2, "block_cnt": 3, "cost": 12, "redeploy_sec": 70.0
  },
  "frames": {
    "attack_windup": 14.0,
    "attack_total": 36.0,
    "projectile_speed": 0.0
  },
  "range": [[0, 0], [1, 0]],
  "skills": [
    {
      "index": 3,
      "sp_init": 20, "sp_cost": 42, "sp_type": "auto", "trigger": "manual",
      "duration_sec": 28.0,
      "effects": [
        { "kind": "range_override", "tiles": [[0,0],[1,0],[2,0],[3,0],[1,1],[1,-1],[2,1],[2,-1]] },
        { "kind": "multi_target", "count": 5 },
        { "kind": "atk_scale", "value": 1.8 }
      ],
      "behavior_id": "mlynar_s3_true_dmg_trait"
    }
  ]
}
```

**关卡数据包（`StagePack`）最小字段**：
- `grid`：二维格子矩阵（高台 `High` / 地面 `Low` / 禁止 `Forbidden` / 蓝门 `End` / 红门 `Start`）
- `routes`：路径检查点序列（含 `Move` / `WaitForSeconds` / `AppearAtPos` / `Disappear` 与 `random_offset`）
- `waves`：出怪时间轴（波次触发帧/前置条件、敌人 ID、路线 ID、重复次数与间隔）
- `consts`：关卡级常数（初始 DP、自然回费速率、最大生命值、部署上限）

### 3.2 机制双层插拔设计（85% 零编译 + 15% 原生扩展）
为避免爬虫每抓取一个新干员/高难 Boss 就必须修改 Rust 源码重新编译，机制执行分为两层：

1. **声明式通用效果层（`EffectSpec`，纯数据驱动，覆盖 ~85% 常规机制）**
   - 启动/热加载时直接把 JSON 中的 `effects` 编译为扁平定长数组（零运行时字符串查找），每帧由内核高速执行。
   - 内置标准原语：属性直接/最终/鼓舞加成（`atk`/`def`/`res`/`aspd`/`interval_delta`）、射程替换、多目标/群体溅射、物理/法术/真实伤害转换、减防/无视防御/脆弱/庇护、眩晕/冻结/束缚/停顿/沉默、回复费用/技力、护盾与周期治疗。
2. **原生行为插件层（`BehaviorId`，静态分派，覆盖 ~15% 复杂特殊机制）**
   - 仅当存在无法用通用原语表达的特殊机制（如特殊召唤物联动、跨阶段变身 Boss、特殊环境地形交互）时，在 `ark_behaviors` 中实现对应 `BehaviorId` 钩子并在 JSON 中引用其名称。
   - **调试期快速验证通道（可选）**：PyO3 层支持给未知 `behavior_id` 临时挂接 Python 回调做快速原型验证，确认真机对账无误后再下沉为 Rust 静态分派，恢复极限吞吐。

### 3.3 增量热注册与惰性距离场预计算
- **坐标统一**：内部采用 `(x, y)` 网格浮点坐标（格子中心为 `(col + 0.5, row + 0.5)`，与游戏逻辑及 `map.ark-nights.com` 的 MAA 坐标保持确定双向转换）。
- **热注册能力**：`GameDatabase` 支持在进程运行期间增量注入或覆写单张图/单个干员/单个敌人（`register_stage` / `register_operator` / `register_enemy`），并在注册关卡时自动预计算该关卡静态路径的**剩余路径距离场**与**单位方向向量**。
  - 无动态路障变化时，每帧敌人移动与“距蓝门剩余距离”查询均为 $O(1)$ 查表；
  - 仅在放置/摧毁路障改变连通性时，递增 `map_topology_version` 并按需重算缓存。

---

## 4. 帧对齐机制与时间系统（核心规范）

> [!IMPORTANT]
> 《明日方舟》底层战斗逻辑固定以 **30 逻辑帧/秒** 推进，最小时间粒度为 $\Delta t = \frac{1}{30}\text{ s}$。无论显示帧率或倍速如何变化，所有时间判定均对齐至该离散时间网格。

### 4.1 两种可切换时钟精度模式（默认 `UnityF32`）
引擎在配置中提供 `ClockMode` 枚举，两者 CPU 性能几乎一致（均为纳秒级运算），核心差异在于临界帧边界是否与 Unity 客户端完全对齐：

| 模式 | 底层计时与舍入规则 | 适用场景 |
| :--- | :--- | :--- |
| **`UnityF32`（默认）** | 使用单精度浮点 `f32` 每帧推进 `dt = 1.0_f32 / 30.0_f32`（实际值 `0.033333335`），帧取整采用 Unity C# `Mathf.Round` 同款的**银行家舍入**（`f32::round_ties_even()`，四舍六入五成双，如 `24.5 → 24`） | **默认生产模式**：最大程度复原真机攻速阈值与长轴单精度浮点边界表现 |
| **`ExactTick`（对照开关）** | 纯整数帧/定点数倒计时（`1 秒 = 30 ticks`，零累积漂移），可选传统四舍五入（`f32::round()`） | 用于理论推导、排查长轴 1 帧边界误差来源的对照实验 |

### 4.2 攻击间隔帧对齐公式
每当单位**发起一次攻击**（或攻速/攻击间隔修正 Buff 生效重算时），按以下公式确定本次实际攻击间隔：

1. **计算有效攻速倍率**（攻速钳制在 $[20, 600]$）：
   $$M_{\text{aspd}} = \frac{\text{clamp}(\text{ASPD},\ 20,\ 600)}{100}$$
2. **计算理论最终攻击间隔（秒）**：
   $$T_{\text{theory}} = \max\left(0.067,\ \frac{T_{\text{base}} + \Delta T}{M_{\text{aspd}}}\right)$$
   其中 $T_{\text{base}}$ 为基础攻击间隔，$\Delta T$ 为固定间隔加减修正（如“攻击间隔增大/缩短 X 秒”）。
3. **换算帧数并取整对齐**：
   $$N_{\text{atk}} = \max\left(1,\ \text{round}(T_{\text{theory}} \times 30)\right)$$
   $$T_{\text{actual}} = \frac{N_{\text{atk}}}{30}$$

> [!TIP]
> **舍入方式细节**：Unity C# 的 `Mathf.Round` 采用 **`float32` 银行家舍入（四舍六入五成双）**。Rust 实现中建议默认提供 `RoundingMode::HalfToEven`（调用 `f32::round_ties_even()`），同时允许切换 `RoundingMode::HalfAwayFromZero`（传统四舍五入）用于真机对账验证。

### 4.3 抬手前摇、后摇与攻击等待三阶段状态机

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Windup: cooldown == 0 且索敌成功\n锁定 target, 计算 N_atk 与 N_windup
    Windup --> Windup: windup_left > 0 (且未被眩晕/冻结/丢失目标)
    Windup --> Idle: 被眩晕/冻结/强控打断 (吞攻)
    Windup --> Backswing: windup_left == 0\n当帧结算伤害或发射弹道 (触发攻回技力)
    Backswing --> Windup: cooldown == 0 且索敌成功\n直接打断剩余后摇进入下次前摇
    Backswing --> Idle: backswing_left == 0 且 cooldown > 0
```

关键约束规则：
- **前摇帧对齐**：基准抬手前摇帧 $F_{\text{windup,base}}$ 按有效攻速倍率（及部分动画加速系数）缩放后同样取整对齐到逻辑帧：
  $$N_{\text{windup}} = \max\left(1,\ \text{round}\left(\frac{F_{\text{windup,base}}}{M_{\text{aspd}}}\right)\right)$$
- **伤害触发帧**：仅在 `windup_left` 递减至 `0` 的**那一逻辑帧**触发出伤或发射弹道；此前目标死亡/脱离射程或自身受硬控，按游戏规则取消本次攻击或转目标。
- **后摇可打断**：`cooldown_left` 与 `windup_left` 从**起手同一帧**开始并行倒计时。只要前摇已完成且 `cooldown_left == 0`，即便后摇动画尚未播完也会立即打断后摇发动下一次攻击。
- **极限高攻速上限**：下一次起手要求同时满足 `windup_left == 0` 且 `cooldown_left == 0`，自然还原高攻速卡前摇的帧上限。

### 4.4 技能、技力、Buff 与再部署的帧对齐规则
| 计时项 | 底层步进与对齐规则 |
| :--- | :--- |
| **技能持续时间** | 初始帧数按 `round(duration * 30)`（或 `UnityF32` 逐帧减 `1/30`）倒计时；归零当帧退出技能状态并清空持续期间 Buff |
| **自动回复技力** | 每帧增加 $\frac{1 \times \text{sp\_rate\_mult}}{30}$；满技力当帧标记 `skill_ready = true` |
| **攻击/受击回复技力** | 严格在**前摇结束出手帧**（攻回）或**受到伤害结算帧**（受击回）增加 1 点技力，技能开启期间按规则暂停回技力 |
| **Buff / 异常状态** | 每帧递减 `1` 帧，剩余为 `0` 时在当前帧 Buff 阶段统一移除并触发属性重算 |
| **再部署 CD** | 撤退/阵亡当帧记录剩余帧数 `round(redeploy_time * 30)`，每帧减 `1` |
| **自然回费（DP）** | 按关卡回费速率（默认 `1 DP / 30 ticks`）累加，跨整数阈值时 `dp += 1`（受上限 99 钳制） |

---

## 5. 每帧固定结算管线（Tick Pipeline）

每一逻辑帧（`frame += 1`）严格按以下 **7 个阶段**顺序执行，确保同帧先后手行为一致：

```mermaid
flowchart LR
    P1["P1. 输入指令"] --> P2["P2. 回费与刷怪"]
    P2 --> P3["P3. 移动与阻挡"]
    P3 --> P4["P4. Buff/控制/技力"]
    P4 --> P5["P5. 索敌与攻击FSM"]
    P5 --> P6["P6. 弹道与伤害结算"]
    P6 --> P7["P7. 死亡/漏怪/清理"]
```

| 阶段 | 执行内容与关键细节 |
| :--- | :--- |
| **P1. 输入指令** | 消费本帧注入的 `Deploy` / `Skill` / `Retreat` 指令；校验费用、格子合法性、再部署 CD、技力就绪；部署成功时分配全局递增的 `deploy_seq`（决定后下先抗仇恨）并触发 `on_deploy` 钩子 |
| **P2. 回费与刷怪** | 推进自然回费累加器；检查当前 `frame` 命中的波次出怪事件（含相对前一波次时间或延迟条件），分配敌人槽位并初始化路径索引 |
| **P3. 移动与阻挡** | 1) 先解除失效阻挡（干员撤退/阵亡/沉睡/阻挡数不足）；2) 为未阻挡的地面敌人按碰撞半径检测并分配可阻挡干员（受隐匿/不可阻挡标签影响）；3) 未被阻挡的敌人按当前有效移速推进路径或停顿计时；4) 积分推拉物理位移 |
| **P4. Buff / 控制 / 技力** | 递减所有 Buff、异常状态（眩晕/冻结/束缚/寒冷/沉默）、技能持续时间、再部署 CD；清理到期效果并标记脏属性重算；推进自动回技力；处理自动触发类技能 |
| **P5. 索敌与攻击 FSM** | 对未受硬控的干员与敌人推进 `AttackState::tick()`；若 `cooldown == 0` 且处于可起手状态则执行索敌并调用 `start_attack()`；若本帧 `windup_left` 归零则立即生成命中事件或发射弹道，触发 `on_attack_hit` / 攻回技力 |
| **P6. 弹道与伤害结算** | 推进所有飞行中弹道（追踪目标或定点落点）；命中后按乘区公式计算最终物理/法术/真实伤害或治疗量，扣减护盾与生命值，触发受击回技力与 `on_damaged` 钩子 |
| **P7. 死亡 / 漏怪 / 清理** | 处理 `hp <= 0` 的单位（触发 `on_kill`、亡语、释放阻挡、归还部署位/进入再部署 CD）；检测到达蓝门终点的敌人（扣减关卡生命值并记录 `Leak` 事件）；回收槽位并更新胜负状态 |

---

## 6. 核心战斗数值与索敌规则

### 6.1 属性最终值计算（防乘区错乱）
对 `ATK`、`DEF`、`RES`、`MaxHP`、`ASPD`、`MoveSpeed` 均维护 `StatModifier` 槽位，严格按方舟乘区顺序结算：

$$\text{Final} = \left( (\text{Base} + \text{DirectAdd}) \times (1 + \sum \text{DirectMul}) + \text{Inspire} \right) \times \prod (1 + \text{FinalMul}) + \text{FinalAdd}$$

其中鼓舞类增益（`Inspire`）同属性只取最高值不叠加，且受限于“仅属性脏标记置位时重算”，避免每帧重复计算。

### 6.2 伤害结算公式
- **物理伤害**：
  $$\text{Def}_{\text{eff}} = \max\left(0,\ (\text{Def} - \text{FlatDefIgnore}) \times (1 - \text{PctDefIgnore})\right)$$
  $$D_{\text{raw}} = \max\left(0.05 \times \text{Atk},\ \text{Atk} - \text{Def}_{\text{eff}}\right)$$
- **法术伤害**：
  $$\text{Res}_{\text{eff}} = \text{clamp}\left((\text{Res} - \text{FlatResIgnore}) \times (1 - \text{PctResIgnore}),\ 0,\ 100\right)$$
  $$D_{\text{raw}} = \max\left(0.05 \times \text{Atk},\ \text{Atk} \times \left(1 - \frac{\text{Res}_{\text{eff}}}{100}\right)\right)$$
- **真实伤害**：$D_{\text{raw}} = \text{Atk}$（无视防御/法抗与减伤，仅受部分特定标签影响）。
- **最终伤害乘区**：
  $$D_{\text{final}} = D_{\text{raw}} \times (1 + \max \text{Fragile}) \times \prod \text{DmgAmp} \times (1 - \max \text{Sanctuary})$$

### 6.3 索敌优先级规则
- **干员索敌（默认）**：过滤射程内、可被选中（非隐匿/非无敌/符合对空对地限制）的敌人 → **优先嘲讽等级高者** → 若为近战阻挡单位，优先自身正在阻挡的敌人（或按分支特性如“优先对空/最低防/最高重”）→ 其余按**沿路径到蓝门剩余距离最小**排序。
- **敌人索敌（默认）**：优先攻击正在阻挡自己的干员；远程敌人则按射程内干员的**嘲讽等级降序 → `deploy_seq` 降序（后下先抗）**选择目标。

---

## 7. 高性能内存布局与并发设计

### 7.1 扁平内存 `WorldState`（Zero Heap Allocation）
为保证 `snapshot()` / `restore()` 达到微秒级且单局跑在 CPU Cache 内，运行时禁止使用 `HashMap`、`Box<dyn Trait>`、`String` 等堆分配类型：

```rust
pub const MAX_OPERATORS: usize = 32;     // 含召唤物/装置
pub const MAX_ENEMIES: usize = 128;      // 同屏敌人上限
pub const MAX_PROJECTILES: usize = 128;  // 同屏弹道上限
pub const MAX_BUFFS_PER_UNIT: usize = 16;

/// 带代数校验的轻量句柄，彻底避免悬空引用与 ABA 问题
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct UnitHandle {
    pub index: u16,
    pub gen: u16,
}

/// 整局可变状态：纯值类型，可直接 Copy/Clone（约 32~64 KB）
#[derive(Clone)]
pub struct WorldState {
    pub frame: u32,
    pub dp_milli: i32,                   // 费用（千分位定点数，避免浮点累加误差）
    pub life_points: i16,
    pub kill_count: u16,
    pub deploy_seq_counter: u32,
    pub rng: Xoshiro256PlusPlus,

    pub squad: [SquadSlot; 13],          // 待部署区与再部署倒计时
    pub operators: FixedArena<OperatorState, MAX_OPERATORS>,
    pub enemies: FixedArena<EnemyState, MAX_ENEMIES>,
    pub projectiles: FixedArena<ProjectileState, MAX_PROJECTILES>,
    pub wave_cursor: WaveSpawnerState,
    pub outcome: BattleOutcome,          // Running | Victory | Defeat
}
```

### 7.2 静态分派行为系统（零虚表开销）
所有干员技能、天赋、模组和敌人特技通过 `BehaviorId(u16)` 枚举在编译期做 `match` 静态分派：
- **优势 1**：可被编译器彻底内联，零虚函数调用开销；
- **优势 2**：每个单位仅需携带 `behavior_id: BehaviorId` 和固定大小的 `custom_vars: [i32; 4]` 状态寄存器，使整个 `WorldState` 依然保持纯平可 `memcpy` 快照。

### 7.3 性能预算目标
- **内存占用**：单个 `WorldState` 约 40 KB，16 线程并行仅占 < 1 MB，完全命中 L2/L3 Cache。
- **单帧耗时**：约 30~80 ns/frame（常规 20~40 活跃单位）。
- **单局耗时**：10,000 帧约 **0.3~0.8 ms**；`Rayon` 16 核并行 `run_batch` 吞吐目标 **> 15,000 局/秒**。

---

## 8. 原生对外接口规范

只暴露正交、零预设策略的原子能力，同时提供 **PyO3 Python 绑定** 与 **CLI**。

### 8.1 Python 绑定 API（`import ark_sim`）
```python
import ark_sim

# 1. 创建可插拔数据库：可整包加载目录，也可随时热注入爬虫产出的 JSON/dict
db = ark_sim.GameDatabase()
db.load_pack_dir("./packs")                      # 批量加载 stages/operators/enemies/overrides
db.register_stage(crawled_stage_json)            # 爬虫新抓的高难图，直接热注册即用
db.register_operator(crawled_operator_json)      # 热注册或覆写干员（含实测前摇补丁）
db.register_enemy(crawled_enemy_json)

# 2. 创建仿真实例（默认 UnityF32 + 银行家舍入，可切换 exact_tick 对照）
sim = ark_sim.Simulator(
    db=db,
    stage_id="main_12-17",
    squad=[
        ("char_151_myrtle", 1),   # (operator_id, skill_index) 面板与练度已包含在 DataPack 或支持覆写
        ("char_4064_mlynar", 3),
    ],
    seed=42,
    clock_mode="unity_f32",       # 默认 "unity_f32" | 可选 "exact_tick"
)

# 3. 原子操作与步进
sim.step(300)                                    # 步进 300 帧（10 秒）
ok = sim.apply(ark_sim.Action.deploy(0, 5, 3, "Left"))
snap = sim.snapshot()                            # 微秒级内存存档
sim.step(600)
sim.restore(snap)                                # 瞬间回滚

# 4. 读取状态与原始事件流
state = sim.state()                              # 当前帧所有单位精确数值快照
events = sim.drain_events()                      # 本段发生的原始事件（Damage/Kill/Leak/SpFull 等）

# 5. 多核并行批量回放（吃满 CPU 核心，释放 Python GIL）
results = ark_sim.run_batch(
    db=db,
    stage_id="main_12-17",
    squad=squad,
    scripts=[script_a, script_b, ...],           # 每个 script 为 [(frame, Action), ...]
    seeds=[42] * len(scripts),
    threads=0,                                   # 0 = 自动使用全部逻辑核心
)
```

### 8.2 薄 CLI 接口（用于无 Python 依赖或任意语言/Agent 直接调用）
- `ark-sim run --stage <id> --input script.json --events`：执行单局并向 `stdout` 输出 JSON 结果与事件流。
- `ark-sim batch --stage <id> --input scripts.jsonl --threads 0`：流式读取 JSONL 批量并发回放，输出每局结果 JSONL。
- `ark-sim export-maa --stage <id> --input script.json --out copilot.json`：将帧级动作序列编译为 MAA Copilot JSON。

### 8.3 MAA Copilot 导出器转换规则
独立于内核之外的纯函数模块，负责把验证通过的帧轴转为真机可执行的 MAA 作业：
1. **绝对时间锚点**：按每段关键状态事件（`kills` 或 `cost_changes`）插入 `ResetStopwatch`，段内动作将帧差 $\Delta f$ 换算为毫秒 `elapsed_time = round(Δf * 1000 / 30)`（若期间开启 2 倍速则除以 2）。
2. **窄窗口降速保护**：当相邻动作间隔或通过抖动测试识别出的安全裕度小于设定阈值（如 < 5 帧）时，自动在动作前插入 `SpeedUp`（切 1 倍速）或 `BulletTime`（1/5 速）。
3. **免识别直出选项**：支持为高频微操节点输出 `Click` / `Swipe`（含 `with_pause`）以降低 MAA 图像识别延迟。

---

## 9. 真机对账与质量验证体系

高保真不是靠主观感觉，而是通过**自动化真机对账测试集（Differential Testing）**强制保证：

### 9.1 对账用例结构（`tests/replays/*.json`）
```json
{
  "stage_id": "main_1-7",
  "seed": 0,
  "squad": [...],
  "actions": [
    { "frame": 182, "type": "deploy", "op": 0, "pos": [4, 3], "dir": "Right" },
    { "frame": 615, "type": "skill", "op": 0 }
  ],
  "checkpoints": [
    { "frame": 300, "dp": 15, "kills": 2, "tolerance_frames": 1 },
    { "frame": 640, "unit_hp": { "enemy_3": 0 }, "tolerance_frames": 1 }
  ]
}
```

### 9.2 校准闭环与抗抖动测试
1. **单机制单元测试**：针对攻速帧对齐表（覆盖 `.4` / `.5` / `.6` 边界与 20/600 攻速极值）、前摇打断吞攻、后摇打断、乘区伤害、后下先抗分别编写独立 `cargo test`。
2. **真机录屏对齐**：录制 30/60fps 真机实战视频，标注操作帧和里程碑帧；每新增一张图或干员机制，将对账用例合入 CI，确保偏差 $\le 1$ 帧。
3. **操作抖动测试（Jitter Test）**：利用 `run_batch` 对同一份脚本施加随机 $\pm k$ 帧（如 $\pm 3$ 帧）的操作偏移，验证所得轴在真机与 MAA 延迟波动下的实际通关率。

---

## 10. 推荐仓库目录结构与开发路线图

### 10.1 Cargo Workspace 结构
```text
ark_sim/
├── Cargo.toml                  # Workspace 定义
├── crates/
│   ├── ark_datapack/           # 标准 DataPack Schema（JSON/MsgPack）+ 校验 + 距离场预计算
│   ├── ark_core/               # 无头 30Hz 仿真内核（WorldState / Tick / UnityF32 帧对齐 / EffectSpec）
│   ├── ark_behaviors/          # 静态分派特殊机制插件库（仅放声明式无法表达的复杂机制）
│   ├── ark_maa_export/         # 帧轴 -> MAA Copilot JSON 导出器
│   ├── ark_cli/                # 命令行入口（run / batch / export-maa）
│   └── ark_py/                 # PyO3 Python 原生模块绑定（maturin 构建，含热注册 API）
├── adapters/                   # 外部数据适配器（完全解耦，存放你的爬虫脚本 / 解包转换脚本）
├── packs/                      # 运行时可插拔数据包目录（stages / operators / enemies / overrides）
└── tests/
    └── replays/                # 真机录屏对账回归测试用例
```

### 10.2 分阶段实施路线图（MVP → 完备）
| 阶段 | 里程碑内容 | 验收标准 |
| :--- | :--- | :--- |
| **M0：骨架与 DataPack 契约** | 搭建 Cargo Workspace，冻结 `StagePack`/`OperatorPack`/`EnemyPack` JSON Schema 与路径距离场预计算 | 不依赖爬虫即可用内置样例 Pack 跑通加载；坐标与 MAA 100% 对齐 |
| **M1：30Hz 内核与帧对齐** | 实现 7 阶段 Tick 管线、默认 `UnityF32` 银行家舍入帧对齐、三阶段攻击状态机、声明式 `EffectSpec` 引擎 | 攻速阈值（含 `.5` 边界）、前摇吞攻、后摇打断、乘区伤害单测全部通过 |
| **M2：接口、热注册与多核并行** | 完成 `snapshot()`/`restore()`、`Rayon` `run_batch`、PyO3 绑定（含热注册接口）与 CLI | Python 热注入 Pack 即刻开跑；单核单局 < 1 ms，16 核 > 10,000 局/秒 |
| **M3：接入爬虫数据与真机对账** | 接入外部爬虫产出的高难图/干员/敌人 Pack，按需补充 `ark_behaviors` 特殊机制并跑真机录屏对账 | 真机录屏回放对账误差 $\le 1$ 帧 |
| **M4：MAA 闭环打通** | 完成 `ark_maa_export`，将 AI 搜索出的轴导出给 MAA 真机实测并回灌校准 | 模拟器高抖动通过率轴在 MAA 真机稳定复现通关 |
