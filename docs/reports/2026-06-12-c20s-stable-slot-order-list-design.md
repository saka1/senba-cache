# 2026-06-12 — c20s 設計: stable-slot + side order-list (Path C shift 全廃)

- 種別: **設計ノート (実装前)**。`sieve_r4` (= 現行 `senba::concurrent::Cache` エンジン) からの差分仕様 + AB protocol。
- 直接の動機: 並行版に残る 2 つの確定済み構造的天井 —
  (i) **Path B/C writer Mutex の critical section 長** (`single-shard-baseline` / `c14s-sweep` T1 fail、`improvement-ideas` §0 課題 (i))、
  (ii) **reader fast path の Acquire load 累積** (`mt-overhead-vs-lib`: T=1 で lib 比 4–15×、~25 ns/op が MT 系単スレ天井) —
  の **共通根が Path C の tag shift である** ことを構造除去で同時に解く。
- 関連:
  - `2026-05-08-c12s-cas-slot-claim.md` — install-at-evicted-pos の棄却理由 (SIEVE 保護期間消滅)。本設計が同じ罠に落ちない根拠を §3 で示す
  - `2026-05-10-c14s-vtune-write-contention.md` / `2026-05-10-c16s-results.md` — ShardHot 線の c2c bouncing が wall-clock を削る定量根拠
  - `2026-05-12-mt-overhead-vs-lib.md` — reader Acquire 累積 = 単スレ ceiling の同定
  - `2026-05-15-r4-vs-c17s.md` / `2026-05-16-senba-concurrent-r4-migration.md` — 継承元 r4 エンジンの soundness model
  - `improvement-ideas.md` §D.3 (writer batching) / §D.4 (G3 系) — 本案は既存 4 案 (ζ/batching/δ/ε) のいずれとも別筋の第 5 案。採用時は §D.7 の優先順位を再評価する
- 命名: c19s は `2026-05-14-arc-less-concurrent-design.md` の仮称として消費済み (実装名 `sieve_r4`)。本 variant は **`sieve_c20s`**。

## 0. TL;DR

c20s = r4 から **tag の lane を固定** (Path C で tags を shift しない) し、SIEVE の順序情報を
`WriterState` 内のサイド連結リスト (`to_head` / `to_tail`: 各 `[u8; 64]`、`sieve_orig` の
linked list を 6-bit インデックス配列として復活させた形) に分離する variant。順序は明示リストが
担うので、c12s が落ちた「配列順 = SIEVE 順の暗黙前提を壊して保護期間消滅」の罠は構造的に
発生しない。oracle 等価は `sieve_orig` (連結リスト実装) との 1:1 対応で構成的に成立する。

帰結が 3 つ連鎖する:

1. **Path C の critical section が O(cap) → O(1)**。shift ループ (平均 ~cap/2 lane ×
   約 6 atomic op/lane、うち 3 が ShardHot 線への load/RMW) が丸ごと消え、Mutex 内は
   version CAS + entry 書き換え + tag store 1 + visited bit 操作 + リストつなぎ替え
   (plain store、mutex 専有) だけになる。
2. **`path_c_epoch` を完全撤去**。epoch の存在理由は「shift 中に無関係な live key の tag が
   EMPTY transient で不可視になる false-miss」だった。lane が動かなければ、安定して存在する
   key が不可視になる瞬間は構造的に消える (§4.1 で linearizability を導出)。reader の
   `get_by_hash` から **epoch 2 Acquire load + epoch 条件 retry が消える**。
3. **tag の ID 領域 6 bit が不要化** (`id = pos` に縮退)。tag は `LIVE | 15-bit HASH` になり、
   false-match 率 1/512 → 1/32768 (64× 減)。`needle` は tag 全 16 bit と直接比較できるので
   SIMD scan の `vpand` も 1 op/chunk 消える。

合格 gate は (a) **skew=1.0 gim T=16 で r4 比 Mops +15%** (Path C 支配帯)、
(b) **skew=1.4 read-heavy T=16 で r4 比 ≥ −2%** (reader 経路の非退行、期待は改善)、
(O) **oracle bit-exact** の同時成立。

## 1. 動機 — Path C shift のコストモデル

`src/concurrent/cache/shard.rs` の `writer_evict_and_install` (r4) は evict_pos から
cap−1 まで tag を 1 lane ずつ詰める。**1 lane あたり**:

| 操作 | atomic op | 対象 line |
|---|---|---|
| `read_live_tag_with_spin(i+1)` | Acquire load ×1 | tags |
| visited の引っ越し (`load` + `fetch_and` + `fetch_or`/`fetch_and`) | load ×1 + RMW ×2 | **ShardHot** |
| `tags[i].store(EMPTY)` → fence → `tags[i].store(next_tag)` | Release store ×2 + fence ×1 | tags |

shift 長は平均 ≈ cap/2 = 32 (cap=64、evict_pos ほぼ一様) なので、**1 eviction あたり
Mutex 内で ~190 atomic op、うち ~96 が ShardHot 線への load/RMW (~64 が RMW)**。
仕上げに `path_c_epoch.fetch_add` が同じ ShardHot 線をもう 1 回 dirty にする。

ShardHot は全 reader が get ごとに `path_c_epoch` を 2 回 Acquire load し、hit ごとに
visited を触る線そのものなので、Path C は

- **最長の critical section** (課題 (i): uniform read-heavy 16T の T1 fail は到着率 ×
  保持時間で決まる飽和。保持時間を ~20× 縮めれば直接緩和)、かつ
- **reader が読む線を最高頻度で Modified に落とす発生源** (課題 (ii): `mt-overhead-vs-lib`
  が同定した「Acquire load ~3 本 × 3–5 ns」のうち 2 本が path_c_epoch)

を兼ねている。c16s の ShardHot co-locate は transfer **距離** を縮めたが、dirty にする
**回数** は手つかず。shift をやめれば回数そのものが消える。

副次的に、shift が存在しなければ `path_c_epoch` / EMPTY transient / reader の epoch 条件
retry / c13s 系で苦労した「shift と Path A store-back の干渉」(`c13s-c16s-path-a-cas-back`)
のバグクラスごと消滅する。

## 2. アーキテクチャ

### 2.1 設計原理

- **lane 固定**: tag は一度 install されたら、その key が evict / remove されるまで同じ
  lane に留まる。Path C は evict した lane に新 entry を**その場で** install する。
- **順序の明示分離**: SIEVE の FIFO 順序 (newest=head / oldest=tail) は per-shard の
  サイド連結リストが持つ。リストは `WriterState` (既に `Mutex<Box<WriterState>>`) 内に
  置き、**mutex 保持者しか触らない** — reader 可視の状態は一切増えない。
- **`id = pos`**: lane が動かないので tag 内 ID は冗長。entries は `entries[pos]` で直引き。

### 2.2 tag layout (16 bit)

```text
bit 15  14                            0
┌─────┬────────────────────────────────┐
│LIVE │          HASH (15 bit)         │
└─────┴────────────────────────────────┘
needle = LIVE | (hash >> 49)
```

- `SCAN_MASK` は全 bit なので **AND 不要**: live tag の 16 bit 全体が needle と一致するか
  どうかで判定できる。AVX2 chunk から `_mm256_and_si256` が 1 op 消える
  (`EMPTY = 0` は LIVE bit を含む needle と決して一致しない、pad lane も同様)。
- `needle_from_hash` の spread 関数 (ID 領域を避けて 9 bit を分配する現行ロジック) は
  単純 shift に縮退。
- false-match 率: 2^−15。full scan (64 lane) あたり期待偽候補 64/32768 ≈ **0.002 個**
  (r4 の 9 bit: 64/512 = 0.125 個)。偽候補 1 個 = entry line touch + version load ×2 なので
  miss-heavy 帯の scan コストが定数的に下がる。
- `id_shift_from_entry_size` / `ID_MASK` / `id_of` の機構は削除。`Entry` の
  `repr(C, align(32))` は seqlock line 局所性のため維持 (pow2 サイズ制約は不要になるが
  layout は変えない)。

### 2.3 WriterState 拡張 (order list)

```rust
const NIL: u8 = u8::MAX;

struct WriterState {
    /// SIEVE hand: entry id (= lane pos) or NIL (= start from tail).
    hand: u8,
    /// Doubly-linked SIEVE order. to_head[id] = the neighbour one step
    /// newer; to_tail[id] = one step older. NIL-terminated.
    to_head: [u8; 64],
    to_tail: [u8; 64],
    head: u8, // newest
    tail: u8, // oldest
    /// Lanes freed by `remove`, reused by warmup install.
    free_ids: Vec<u8>,
    next_fresh_id: u8,
}
```

- 追加 footprint 128B + 数 byte。`WriterState` は Box 済みなので `ShardHot` の layout
  (`Mutex` payload = pointer 1 本) は不変、`const _: ()` の sizeof=64 assert もそのまま。
- リスト操作は全て plain store (mutex 配下、atomic 不要)。cache-coherence 上は mutex
  保持 core の専有 line で、reader と競合しない。

### 2.4 Path C (evict + install) 新シーケンス

```text
1. hand walk: cur = (hand != NIL) ? hand : tail
   while visited(cur): visited.fetch_and(!bit(cur)); cur = to_head[cur] or wrap to tail
   evict_id = cur                                    // ≦ 数 fetch_and (amortised ~1)
2. version CAS even→odd on entries[evict_id]         // readers/Path A を排他
3. ManuallyDrop::take 旧 K/V → defer (crossbeam-epoch、r4 と同一)
4. ptr::write 新 K/V
5. version store even (Release)
6. visited.fetch_and(!bit(evict_id))                 // 新 entry は unvisited
7. tags[evict_id].store(LIVE | new_hash, Release)    // 単一 store、EMPTY transient なし
8. list: unlink(evict_id) → link_at_head(evict_id);  hand = to_head[旧 evict_id] or NIL
```

- tags への store は **1 回** (r4: 平均 ~65 回)。ShardHot への RMW は visited 1–2 回
  (r4: ~65 回)。`path_c_epoch.fetch_add` は存在しない。
- `len` は不変 (evict+install で net 0、r4 と同じ)。
- step 7 の前に旧 needle で probe した reader は tag 一致 → version odd → `Racing`、
  step 7 の後は tag 不一致 → miss (evict 済み key の miss = 正答)。§4.1 参照。

### 2.5 Path B (warmup install) / remove / clear

- **Path B**: free lane を取得 (`free_ids.pop()` or `next_fresh_id`) → entry 書き込み
  (version 0) → `fence(Release)` → `tags[id].store(LIVE|hash, Release)` →
  `link_at_head(id)` → `len += 1`。r4 とほぼ同型、install 先が「`tags[len]`」から
  「free lane」に変わるだけ。
- **remove**: writer_find → version claim → `ManuallyDrop::take` → tag を **EMPTY 直 store**
  (shift なし) → unlink → visited bit clear → `len -= 1` → `free_ids.push(id)` →
  defer drop。hand が removed id を指していたら `hand = to_head[id]`。
  r4 の remove shift ループ (Path C と同型のコスト) も消える。
- **clear**: 全 live lane を take + EMPTY store、リスト/visited/len/free_ids リセット。
  epoch bump 不要 (per-lane EMPTY が即時可視)。
- **live lane の非連続化**: remove で穴が空くため「`tags[0..len]` が live prefix」不変条件は
  廃止。reader scan はもともと全 lane を舐めて LIVE bit で弾く設計 (c17s Step 1 で
  `pos < len` filter 削除済み) なので影響なし。`writer_find` は `0..len` 走査から
  全 lane 走査 (LIVE skip) に変更する。

### 2.6 Reader 変更

```text
get_by_hash:
  needle = LIVE | (hash >> 49)
  pin_for::<V>()                          // r4 と同一 (reclamation 用、§4.3)
  for attempt in 0..MAX_READER_RETRY:
      (v, racing) = find_get(key, needle)
      if v.is_some(): return v
      if !racing: return None             // epoch 比較条件は存在しない
      spin_loop()
  None
```

- **削除**: `path_c_epoch` の before/after 2 Acquire load、epoch 不一致による rescan。
- **維持**: `racing` (version 奇数 = Path A / Path C in-flight) のみによる bounded retry。
  retry 枯渇時に None を返す bounded false-miss は r4 から意味論不変 (§4.2)。
- `try_candidate` は `id = pos` になる以外不変 (tag Acquire load → version seqlock →
  bit-copy → K::eq → V::clone → conditional visited fetch_or)。
- SIMD twin (`find_get_avx2` / scalar / 将来の NEON) は `vpand` 削除 + 直接比較に簡素化。

### 2.7 ShardHot

```rust
#[repr(C, align(64))]
struct ShardHot {
    writer: Mutex<Box<WriterState>>,
    visited: AtomicU64,
    len: AtomicUsize,
    // path_c_epoch: 削除
}
```

ShardHot を dirty にする経路は visited の set/clear と len (Path B/remove のみ) に縮退。
reader hit の conditional `fetch_or` (c11s 由来) は維持。

### 2.8 削除されるもの (棚卸し)

| 機構 | r4 での役割 | c20s |
|---|---|---|
| Path C shift ループ | SIEVE 順序の配列内維持 | order list が代替、**全削除** |
| remove shift ループ | 同上 | 同上 |
| `path_c_epoch` + reader 2 load + epoch 条件 retry | shift transient の false-miss 補償 | transient 自体が消滅、**全削除** |
| EMPTY transient (`store(EMPTY)` → fence → `store(next)`) | shift 中の中間状態 | **全削除** |
| `read_live_tag_with_spin` (shift 内) | shift 中の EMPTY スピン | Path C hand walk では不要化 |
| tag ID 6 bit + `id_of` / spread `needle_from_hash` | shift で pos と id が乖離するため | `id = pos`、**全削除** |
| SIMD `vpand` | ID bit のマスク除去 | tag 全 bit 比較、**削除** |

## 3. SIEVE 等価性 — c12s との違い

c12s (install-at-evicted-pos) の棄却理由は「**配列順 = SIEVE 順という暗黙前提を保ったまま**
lane を再利用したため、新 entry が hand 直前 (visited=0) に置かれ即 evict 候補になり、
保護期間が消滅した」こと (`c12s-cas-slot-claim`)。

c20s は順序を lane から**明示的に分離**する。新 entry は lane こそ evict 跡地だが、
order list 上は常に head (newest) に link され、hand は list 順 (tail → head 方向) で
歩く。これは `sieve_orig` の連結リスト (insert at head / hand walks toward head /
wrap to tail) と **1:1 対応**:

| sieve_orig | c20s |
|---|---|
| `Node` の linked list | `to_head` / `to_tail` の u8 インデックスリスト |
| `hand: *Node` | `hand: u8` (id) |
| `node.visited` | `visited` bitmap の bit (pos = id) |
| insert at head | `link_at_head(id)` |
| evict at hand → hand = 次 (head 方向) | 同一 |

単スレ実行では各 op の状態遷移が同型なので eviction 列は bit-exact 一致するはず。
oracle gate (§7 Step 1) で機械検証する。ST 系列が連結リストを捨てた理由 (per-node alloc +
pointer chasing) はここでは該当しない: リストは 128B の配列で alloc ゼロ、writer-only。

## 4. Soundness — race 棚卸し

### 4.1 「epoch なし」での reader linearizability

主張: **安定して存在する key X の get が None を返す実行は、X が不在だった瞬間を含む実行に
限られる** (= miss は linearizable)。

- X が live の間、X の tag は lane p に**不変値** `LIVE|hash(X)` で存在し続ける。lane p を
  変異させる writer は X 自身の evict / remove / Path A のみ (Path A は tag 不変)。
- よって full scan が lane p を読んだ瞬間に X の tag が無い ⟺ その瞬間 X は未 install
  または evict 済み。
- 「X が lane p から evict され、同一 scan 中に lane q へ再 insert された」場合
  (reader が q を install 前に、p を evict 後に読む) も、evict@p と install@q の間に
  **X が不在の瞬間が実在する**ので miss は linearizable。
- r4 で epoch が必要だったのは「X が**一度も不在にならない**のに shift transient で
  両 lane から見えなくなる」ケース。lane 固定でこのケースは構造的に存在しない。

### 4.2 既存 race の継承 (変更なし)

- **race α (torn read)**: entry seqlock (version 偶奇 + bit-copy + 再 load) は r4 と
  同一。Path C の version claim → take → write → release も同型。
- **race β/γ (K/V の UAF)**: `ManuallyDrop::take` + `crossbeam-epoch` の
  `defer_unchecked` による reclamation は r4 と同一に維持する。
  **注意**: 削除するのは seqlock としての `path_c_epoch` であり、reclamation の
  crossbeam-epoch は別物 (同名衝突に注意)。reader の `pin_for::<V>()` も不変。
- **bounded false-miss**: `MAX_READER_RETRY` 枯渇時の None は r4 にも存在する既知意味論
  (c14s 系譜)。c20s では retry 発火条件が縮む (racing のみ) ため頻度はむしろ減る。

### 4.3 新規に検討した race

- **evict 跡地 lane への旧 needle probe**: tag 一致 (store 前) → version odd → Racing。
  tag store 後 → 不一致 → miss (正答)。version store(even) → tag store の順なので、
  新 tag を見た reader は必ず new entry の偶数 version 以降を観測する (どちらも Release、
  reader は Acquire 連鎖)。
- **visited の誤帰属**: reader の `fetch_or(bit(p))` が「probe 時点の住人」と「bit が
  効く時点の住人」で異なる可能性 (evict と並走)。効果は「新 entry が 1 周分 evict 耐性を
  余分に得る」のみで HR への摂動は bounded。r4 の shift 中 visited 引っ越しにも同型の race
  が存在しており、悪化ではない。oracle (単スレ) は exact。
- **Path A vs Path C の lane 取り合い**: Path A は version CAS でしか進めず、Path C が
  claim 中なら CAS fail → mutex escalate。r4 と同一の protocol で被覆。むしろ
  「shift で (pos, id) 対応が動く」クラスの bug (c13s の CAS-back 案件) が消える分単純。

### 4.4 検証手段

oracle + `concurrent_invariants_under_zipf` soak (debug 200 runs、c13s-c16s flake の
回帰枠) + ASan / TSan stress (`r4-sanitizer` の手順を流用、TSan の seqlock false-positive
台帳と突き合わせ)。Loom は r4 同様 scope 外 (crossbeam-epoch 非対応)。

## 5. 定性コストモデル (期待値)

| 指標 (cap=64/shard) | r4 | c20s | 根拠 |
|---|---:|---:|---|
| Path C critical section 内 atomic op | ~190 | **~6 + hand walk (amortised ~1 RMW)** | §1 / §2.4 |
| 〃 ShardHot 線への RMW | ~65 | **1–2** | visited 引っ越し全廃 |
| eviction による ShardHot dirty event | shift ~65 + epoch 1 | **1–2** | reader の visited/len load が Shared 維持しやすく |
| reader get あたり共有 Acquire load | epoch×2 + scan + seqlock | **scan + seqlock のみ** | `mt-overhead-vs-lib` の ~25 ns/op ceiling の 2/3 本中 2 本を除去 |
| miss scan あたり期待偽候補 | 0.125 | **0.002** | HASH 9→15 bit |
| SIMD chunk あたり op | load+and+cmpeq+movemask | load+cmpeq+movemask | §2.2 |
| reader retry rescan | Path C ごとに全並走 reader が発火しうる | racing 時のみ | §2.6 |

効きが大きい順の予想: ① write/miss-heavy 帯 (gim、低 skew、uniform) — CS 短縮が直撃。
② 高 T read-heavy — ShardHot bounce 減 + retry 消滅 (p99 改善も期待、`r1-vs-moka` の
p99 軸で観測可能)。③ T=1 — epoch 2 load 分の定数減 (数 ns/op、`mt-overhead-vs-lib` の
ceiling 押し上げ)。

リスク (退行しうる箇所): hand walk が配列順 scan から pointer-chasing になる dep chain
延長 (ただし対象は 128B = 2 line、SIEVE の amortised walk 長は ~1)。T=1 の
eviction-dominant cell (gate (a) の T=1 行) で監視する。

## 6. 実装スコープ

1. `research/src/experimental/sieve_c20s.rs` — `sieve_r4.rs` からのコピー派生。
   §2 の差分 (tag layout / WriterState / Path B/C / remove / reader retry 条件) を適用。
2. `research/src/experimental/mod.rs` — 登録。
3. `research/src/bin/bench_concurrent.rs` — `--variant c20s` arm。
4. `research/tests/oracle.rs` — `c20s_1shard_matches_orig_on_synthetic_zipf`
   (r4/c17s 版と同型、4 (skew, cap) 構成)。
5. (採用後の Phase 2) `src/concurrent/cache/shard.rs` への lift +
   `sieve_concurrent_perf` baseline AB (>5% gate) + `senba-concurrent-r4-migration` と
   同枠の full sweep。本設計ノートのスコープは research variant の採否判定まで。

## 7. 検証 step

### Step 1: 正しさ (gate O)

```bash
cargo test -p senba-research sieve_c20s
cargo test -p senba-research --test oracle c20s
cargo test --workspace
```

合格条件: oracle 4 構成 diff=0、`concurrent_invariants_under_zipf` debug soak 200 runs
clean、全テスト pass。

### Step 2: 書き込み帯 AB (gate (a))

```bash
./target/release/bench_concurrent --variant senba_concurrent,c17s,c20s \
    --threads 16 --shards 512 --cap 4096 --keys 100000 --skew 1.0 \
    --ops 40000000 --warmup 1000000 --trials 5            # gim (50/50)
```

**Gate (a)**: `c20s_mops / r4_mops >= 1.15` (skew=1.0 gim T=16)。T ∈ {1, 4} も採取し、
T=1 で ≥ 0.98 (hand walk dep chain の退行監視)。

### Step 3: 読み出し帯 AB (gate (b))

```bash
./target/release/bench_concurrent --variant senba_concurrent,c17s,c20s \
    --threads 16 --shards 512 --cap 4096 --keys 100000 --skew 1.4 \
    --ops 40000000 --warmup 1000000 --trials 5 --op-mix read-heavy
```

**Gate (b)**: `c20s_mops / r4_mops >= 0.98`。期待は epoch load 除去 + bounce 減で正側。

### Step 4: thread sweep + V=String + 実 trace

- T ∈ {1,2,4,8,16} × {gim@1.0, read-heavy@1.4} × {u64, string}
  (`cseries-string-baseline` の 12 セル枠 + uniform read-heavy を追加 — T1 fail cell の直接観測)
- Twitter cluster019/006 + ARC OLTP/DS1 (`r1-vs-moka` 系の cap 設定を流用)、HR が
  r4 と ±0.1pp で並走することを確認 (§4.3 の visited 誤帰属が実 trace で増幅しないか)

### 合否判定

| Gate (a) | Gate (b) | 判断 |
|---|---|---|
| ✓ | ✓ | **採用** → Phase 2 (lib lift) へ |
| ✓ | ✗ | reader 経路の何かが想定外 (retry 条件変更 or scan 簡素化の副作用)。disasm + 部分 revert で切り分け |
| ✗ | ✓ | CS 短縮が Mops に乗っていない → mutex word bounce が次の支配項である証拠。§9 の batching/ζ を c20s 上で再評価 |
| ✗ | ✗ | reject。r4 据え置き、本ノートの §1 コストモデルの何が誤っていたかを results 側に記録 |

## 8. 反証リスト (実装前の仮説)

| # | 仮説 | 検証手段 |
|---|---|---|
| 1 | Path C CS の atomic ~190 → ~6 化で gim/低 skew 帯の Mops が +15% 以上 | gate (a) |
| 2 | path_c_epoch 撤去 + ShardHot dirty 減で read-heavy 高 T は中立以上 | gate (b) |
| 3 | order list の hand walk は T=1 でも退行を作らない (≥ 0.98) | Step 2 T=1 |
| 4 | HASH 15 bit 化の偽候補減は miss-heavy (uniform) で観測可能な正の寄与 | Step 4 uniform |
| 5 | eviction 列は sieve_orig と bit-exact (§3 の 1:1 対応) | gate (O) |
| 6 | reader retry 発火率が下がり p99 が改善する | Step 4 の p99 列 |
| 7 | 実 trace HR は r4 と ±0.1pp (visited 誤帰属は無視可能) | Step 4 HR 列 |

## 9. スコープ外 / 隣接案との関係

- **writer batching (§D.3) / ζ sub-shard (§D.4)**: 動機の大半 (長 CS の amortize / 1/K 化)
  を c20s が源流で除去するため、**c20s の結果を見てから再見積もり** (gate 判定表 ✗/✓ 行)。
  残るのは mutex word 自体の acquire bounce で、これは shards 数 (cap/8 採用済) が主対策。
- **per-shard > 64 (Slot8 路線、§E.1)**: tag から ID が消えたことで「6-bit ID 制約」が
  消滅し、per-shard 上限の制約は visited bitmap (`AtomicU64` 1 本) だけになる。
  `[AtomicU64; 4]` 化で 256 ent/shard が開けるが、hand walk / LongAdder 系との
  相互作用があるので別ノートで扱う。
- **V: !Copy ギャップ (r4 の対 c17s −31%)**: pin 償却 / seize 移行 / `get_with`
  (zero-clone read API) は本案と直交。別設計ノートで起案予定。
- **NEON twin / AVX-512 V1**: scan 簡素化 (§2.2) で twin の移植コストはむしろ下がる。直交。
- **Loom / formal 検証**: r4 同様 scope 外 (crossbeam-epoch 非対応)。miri は AVX2 cfg
  非互換のため scalar twin のみ対象。

## 10. 想定 deliverable

- `research/src/experimental/sieve_c20s.rs` + `mod.rs` 登録
- `research/src/bin/bench_concurrent.rs` の variant arm
- `research/tests/oracle.rs` の c20s arm
- 計測結果 report: `docs/reports/<date>-c20s-results.md` (gate 合否表 + sweep)
- `docs/reports/index.md` の 2 行 (本設計ノート + 結果 report)
- 採用時: Phase 2 lift の移行 report (`senba-concurrent-r4-migration` と同枠)
