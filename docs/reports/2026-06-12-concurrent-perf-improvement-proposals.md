# 2026-06-12 — 並行版 senba 性能改善 提案一覧 (非実行アプローチによる起案)

- 種別: **改善案レポート (実装・計測前)**。過去レポートの定量結果と現行
  `src/concurrent/cache/shard.rs` (r4 エンジン) のコードレビューから、定性モデリングのみで
  有望案を選定・優先度付けしたもの。**実装と性能評価は別セッションで行う前提**で、各案に
  実装スコープと検証セルを明記する。
- 入力にしたレポート: `mt-overhead-vs-lib` (reader Acquire 累積 = MT 系単スレ天井 ~25 ns/op)、
  `c14s-vtune-write-contention` / `c16s-results` (ShardHot c2c bouncing)、
  `single-shard-baseline` / `c14s-sweep` (T1 uniform read-heavy 16T fail)、
  `senba-concurrent-vs-c17s` / `r4-vs-c17s` / `senba-concurrent-r4-migration`
  (V: !Copy の対 c17s −31〜−34%)、`c18s-results` (「次の天井は write/Mutex 側」)、
  `improvement-ideas.md` §D (既存案 ζ/batching/δ/ε との位置関係)。

## 0. TL;DR — 攻撃対象と提案マップ

確定済みの天井は 3 つ:

- **(i) Path B/C writer Mutex の critical section 長** — uniform read-heavy 16T fail、
  c14s 以来未解決 (`improvement-ideas` §0 課題 (i))
- **(ii) reader fast path の Acquire load 累積** — T=1 で lib 比 4–15×、~25 ns/op が
  c/r 系の単スレ ceiling (`mt-overhead-vs-lib`)
- **(iii) V: !Copy の soundness コスト** — `senba::concurrent` 固有の最大退行
  (c17s 比 Twitter −31% / ARC −34%)

| # | 案 | 効く天井 | 期待効果 (定性) | 実装規模 | リスク | 状態 |
|---|---|---|---|---|---|---|
| P1 | **c20s: stable-slot + side order-list** | (i)+(ii) | Path C の CS 内 atomic ~190→~6、reader −2 Acquire load + retry 撤去、HASH 9→15 bit | 中 | 中 | **設計ノート済**: `2026-06-12-c20s-stable-slot-order-list-design.md` |
| P2 | **V: !Copy ギャップ 3 点セット** (pin 償却 or seize / writer pin 重複排除 / `get_with` API) | (iii) | −31% ギャップの主成分 (per-op fence) を除去、`get_with` は V=String hit の malloc 自体を回避 | 小〜中 | 中 (reclamation 遅延設計) | 本レポート §2 |
| P3 | **visited shift の O(1) 化** (P1 の縮小版・排他) | (i) | eviction あたり ShardHot RMW ~65→~2 | 小 | 低 | 本レポート §3 |
| P4 | **NEON reader twin** | aarch64 全般 | Graviton/Apple Silicon で scan が scalar 64 周 → 4 chunk | 小〜中 | 低 | 本レポート §4 |
| P5 | **writer batching / ζ sub-shard の再ランク** | (i) 残余 | P1 採否後に再見積もり | — | — | 本レポート §5 |
| P6 | **小ネタ 2 件** (Path A visited 条件化 / 計測セル追加) | (i) 微減 / 体制 | 1–2 行 diff × 2 | 極小 | ほぼゼロ | 本レポート §6 |

推奨着手順: **P6 → P2-b → P1 (設計ノートに従い実装) → P2-a/c → P4**。P3 は P1 を
見送る場合のみ (P1 で shift 自体が消えるため排他)。

---

## 1. P1: c20s — stable-slot + side order-list (本命)

詳細は `2026-06-12-c20s-stable-slot-order-list-design.md` (tag layout / WriterState /
soundness 導出 / gate 付き検証 step まで実装可能な粒度で記載済み)。要旨のみ:

- Path C の tag shift を全廃して lane を固定、SIEVE 順序を `WriterState` 内の
  `to_head`/`to_tail: [u8; 64]` (sieve_orig の連結リスト復活形、writer-only) に分離。
- 帰結: ① writer CS が O(cap)→O(1)、② `path_c_epoch` 完全撤去 (reader −2 Acquire load
  + retry 条件縮小)、③ `id = pos` 化で tag HASH 9→15 bit (偽候補 64× 減) + SIMD `vpand` 削除。
- c12s の罠 (保護期間消滅) は明示 order list で構造回避、oracle 等価は sieve_orig との
  1:1 対応で構成的。
- Gate: (a) skew=1.0 gim T=16 で r4 比 +15% / (b) skew=1.4 read-heavy T=16 で ≥ −2% /
  (O) oracle bit-exact。

## 2. P2: V: !Copy ギャップ (対 c17s −31〜−34%) の解消

`r4-vs-c17s` / `r4-migration` で確定した通り、退行の正体は soundness 確保コスト
(reader `epoch::pin` + writer defer 機構)。クローン自体は c17s も払っているので、
ギャップ成分と絶対値成分を分けて 3 点で攻める。

### P2-a. reader pin の償却 (ギャップ成分・本丸)

- **現状**: `get_by_hash` / `peek_by_hash` が op ごとに `pin_for::<V>()`
  (shard.rs `pin_for`)。crossbeam の pin は TLS handle access + **初回 SeqCst fence** で、
  per-op fence が hit あたり ~3–5 ns 乗る。`needs_drop::<V>()` fold により V: Copy では
  ゼロ — つまりこのコストは V: !Copy 専属で、−31% の主成分候補。
- **案 A (crossbeam 続投)**: TLS に pinned `Guard` を保持し、N op (例 64) ごとに
  `Guard::repin()`。fence が N 分の 1 に償却される。
  - **設計リスク**: idle reader が pin を持ち続けると global epoch が進まず
    reclamation が無期限停止する (QSBR 古典問題)。op カウント駆動 repin に加え、
    「get を呼ばないスレッドは pin を持たない」保証 (drop on idle / scope guard) が要る。
    reclamation backlog の bound を `r4-vs-c17s` Phase 2 と同じ ASan stress で実測すること。
- **案 B (seize 移行)**: `seize` (papaya 採用) は per-object era 方式で idle reader 問題が
  構造的になく、per-op コストも crossbeam pin より軽いと主張されている。defer 側 API
  (`defer_drop_if_needed` / `defer_drop_kv_if_needed` / `on_evict` の defer) の置き換えが
  必要で diff は A より大きいが、設計が素直。
- **進め方**: A を先に実装して AB (diff 最小)、backlog bound が運用に耐えなければ B。
- **検証セル**: `cseries-string-baseline` の 12 セル枠 (c17s / r4 / 新版 × {u64, string}
  × T ∈ {4,8,16})。u64 が ±0% (fold 維持の確認、`cargo asm` で `pin` シンボル 0 件) /
  string read-heavy T=16 で +10% 以上が目標ライン。

### P2-b. writer 側 pin の重複排除 (即日サイズ)

- **現状**: `try_path_a` 成功パスで find 用に pin → `defer_drop_if_needed` が**もう一度**
  `epoch::pin()` (shard.rs の `defer_drop_if_needed` / `defer_drop_kv_if_needed` /
  `writer_evict_and_install` 末尾の `epoch::pin()` — それぞれ呼び出しごとに pin し直す)。
  V: !Copy の insert 1 回で pin 2 回。
- **案**: insert 系入口で 1 回 pin して `&Guard` を defer ヘルパに引き回す。diff 小、
  意味論不変。
- **検証**: string gim セルで方向確認 (単独では数 % 未満の見込み、P2-a と同梱で良い)。

### P2-c. `get_with` — zero-clone read API (絶対値成分)

- **現状**: `get` は hit ごとに `V::clone` — V=String なら **hit ごとに malloc + memcpy**。
  これは c17s も払うのでギャップ要因ではないが、絶対値では最大級。
- **案**: `get_with<R>(&self, key: &Q, f: impl FnOnce(&V) -> R) -> Option<R>` を追加。
  seqlock 検証済み bit-copy (`try_candidate` の `buf`) 上で `f` を呼ぶだけ。
  - **soundness**: 現行の `V::clone` 呼び出しと同一の論法 — pin が `f` 終了まで
    defer された heap を保持し、`f` は `&V` を閉包外に持ち出せない (lifetime で強制)。
    追加の unsafe 面はない。
  - visited promote は `get` と同じ conditional fetch_or (peek 系亜種
    `peek_with` も対で検討)。
  - read-mostly V=String では clone ベースの c17s を絶対値で抜きうる。moka も
    entry API 系を持つので `docs/api-comparison.md` 的にも自然な追加。
- **検証**: bench_concurrent に `--op-mix read-heavy` の get_with 版 arm を足すか、
  `sieve_concurrent_perf` に string get_with セルを追加して clone 版と AB。

## 3. P3: visited shift の O(1) 化 (P1 を採らない場合のみ)

- **現状**: `writer_evict_and_install` / `remove` の shift ループが lane ごとに
  `hot.visited` へ load + fetch_and + fetch_or の ~3 op — eviction あたり ShardHot 線
  ~65 RMW (P1 設計ノート §1 のコストモデル参照)。
- **案**: ST 側で採択済みの Cut B u64 idiom (`shift_visited_down_in_place`、
  `find-evict-pos-optimization-results` 参照) と同じ bit 演算で**シフト後の visited word を
  1 回で算出**し、`fetch_update` の CAS 1 本で適用。並行 reader の `fetch_or` と交錯した
  場合の bit 帰属の曖昧さは現行 per-lane 引っ越しにも同型に存在する (lost/誤位置 visited)
  ので意味論は悪化しない。単スレ oracle は exact 維持。
- **同梱候補 (分離評価)**: tag の `store(EMPTY)` → fence → `store(next_tag)` 二重 store の
  単一 store 化。reader 可視性の再導出が要る (EMPTY transient を消すと duplicate-tag
  transient に変わる) ので、visited O(1) 化とは別 commit で AB すること。
- **検証セル**: skew=1.0 gim T ∈ {4,16} (eviction-dominant)。oracle + soak は P1 と同枠。
- **注意**: P1 (shift 全廃) が採用されたら本案は消滅する。P1 の gate fail 時の
  フォールバックとして保持。

## 4. P4: NEON reader twin (crates.io 戦略)

- **現状**: `find_get` / `find_lockfree_for_path_a` に aarch64 挿入点がコメントで予約済み、
  実体は scalar twin (64 lane を 1 本ずつ atomic load + 分岐)。Graviton / Apple Silicon
  では reader scan が x86 比で構造的に不利なまま。
- **案**: `vceqq_u16` + `vshrn_n_u16` (64-bit narrow mask の定石) で AVX2 twin と対称な
  16-lane chunk scan を実装。dispatch は既存の `has_avx2_bmi1` フラグを
  「unified SIMD enabled」として流用する設計が既にコメント化されているのでそれに従う。
  P1 採用後なら `vand` 不要 (tag 全 bit 直接比較) で更に短い。
- **期待**: scan が 64 iteration → 4 chunk。hit/miss 両 path の定数部が数倍縮む見込み
  (定量は ARM 実機待ち)。公開ライブラリとして「ARM は scalar」の弱点解消が主目的。
- **検証**: correctness は scalar twin との等価性テスト (x86 上でもロジックは
  `cfg(target_arch)` でビルド確認、CI に aarch64 cross-check 追加 —
  `concurrent-scalar-fallback` の follow-up と同件)。性能は ARM 実機 (Graviton) で
  bench_concurrent。

## 5. P5: writer batching / ζ sub-shard の再ランク

`improvement-ideas` §D.7 で筆頭だった ζ sub-shard と writer batching (§D.3) は、
**動機の大半 (長い CS の amortize / CS 競合の 1/K 化) を P1 が源流除去する**ため、
P1 の結果待ちに格下げするのが本レポートの提案。判断テーブル:

- P1 gate (a) ✓ → 残る write 側コストは mutex word の acquire bounce のみ。対策は
  shards 数 (cap/8 採用済) が主で、batching/ζ の ROI は低い見込み。
- P1 gate (a) ✗ (CS 短縮が Mops に乗らない) → mutex word bounce が支配項である証拠に
  なるので、batching (acquire 回数を 1/batch に) を c20s 構造の上で再評価する。
- δ / ε (lock-free install 系) は P1 が order list で SIEVE 等価を保ったまま CS を
  縮めるため、優先度は据え置きで最後尾。

## 6. P6: 小ネタ (即日、リスクほぼゼロ)

### P6-a. Path A / writer_update_in_place の visited `fetch_or` 条件化

- **現状**: reader 側 (`try_candidate`) は c11s の教訓で load-then-fetch_or に条件化済み
  なのに、**writer 側は無条件** — `try_path_a` 末尾と `writer_update_in_place` 末尾の
  `self.hot.visited.fetch_or(mask, Ordering::Relaxed)`。
- **案**: reader と同じ `if load & mask == 0 { fetch_or }` に。hot-key 連続 update 時の
  ShardHot 線 Modified 遷移を削る。1–2 行 diff × 2 箇所。
- **検証**: skew 1.2–1.4 gim T=16 で方向確認 (単独では小さい、他案と同梱可)。

### P6-b. 並行 perf-gate のセル補強 (計測体制)

- **教訓**: 単スレ perf-gate は Arc<V> 時代の −34% 構造退行を一切検出できなかった
  (`senba-concurrent-vs-c17s`)。`sieve_concurrent_perf` のセル行列に
  **V=String × 高 T** と **uniform read-heavy 16T** (T1 fail cell) が入っているか確認し、
  欠けていれば追加する。P1/P2 の AB を gate に乗せる前提整備でもある。
- 注意: gate ファイル編集は保存済み baseline を無効化する (CLAUDE.md) ので、
  P1/P2 の baseline 取得**前**に済ませること。

---

## 7. 本レポートの位置づけと次セッションへの引き継ぎ

- 実測ゼロの机上起案なので、各案の「期待効果」は仮説。**採否は必ず各 §の検証セルの
  AB で判定**し、結果は `docs/reports/<date>-<案>-results.md` に記録して本レポートと
  `improvement-ideas.md` §D の該当行を更新する。
- 着手順 (再掲): P6 → P2-b → P1 → P2-a/c → P4。P3 は P1 fail 時のみ。
- P1 は設計ノート (`2026-06-12-c20s-stable-slot-order-list-design.md`) に実装スコープ・
  gate・反証リストまで揃っているので、そのまま実装に入れる。P2-a は案 A/B の分岐判断が
  あるため、実装前に backlog bound の合否ラインだけ決めておくとよい。
