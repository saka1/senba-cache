# lru-vs-minimoka-vs-senba pareto

単スレ pareto: `lru::LruCache` (LRU) / `mini_moka::unsync::Cache` (W-TinyLFU) / `senba::Cache` (SIEVE) を ARC paper trace P1..P14 + Zipf 合成で並べる。
最新分析は [`docs/reports/2026-05-11-lru-vs-minimoka-vs-senba-pareto.md`](../../reports/2026-05-11-lru-vs-minimoka-vs-senba-pareto.md) を参照。

計測環境: AWS `c8i.2xlarge` (Granite Rapids, Ubuntu) 上で SkyPilot 経由起動、`taskset -c 0` で物理コア 0 にピン。

このディレクトリは**最新スナップショット**の置き場で、過去版は git history が持つ (上書き運用)。

## 構成

- [`bench.yml`](bench.yml) — SkyPilot task spec (apt + rustup + mokabench clone + cargo build → ARC + Zipf を流して `~/{arc,zipf}.csv` を emit)
- [`run.sh`](run.sh) — SkyPilot launcher。cluster 起動 → rsync で `data/{arc,zipf,cpu-topology}*` 取得 → `plot.py` まで一括 → cluster teardown
- [`plot.py`](plot.py) — `data/*.csv` から `figures/*.png` を再生成 (uv project は `scripts/`)
- `data/arc.csv` — preset (P1..P14) × variant × capacity
- `data/zipf.csv` — α∈{0.8,1.0,1.2} × variant × capacity sweep {1k,4k,16k,64k,256k}
- `data/cpu-topology.txt` — 実 run の `lscpu -e` 出力 (cpu 0 が物理コアであることの確認用)
- `figures/pareto-grid.png` — 全 trace を 1 figure に統合した Pareto grid (ns/op vs HR)

## 再現

```bash
docs/benchmark/lru-vs-minimoka-vs-senba-pareto/run.sh
```

事前: SkyPilot の AWS credentials が `uv run --project scripts sky check` で通っていること。`external/mokabench` submodule は **remote 側で直接 git clone する** (.skyignore で `/external` は workdir から除外) ので、ローカル側の init は不要。

環境変数:

- `REGION` — AWS region (default `us-west-2`)
- `USE_SPOT` — `1` で spot、default は on-demand (本 sweep は数時間級のため spot preempt 回避)
- `CLUSTER` — SkyPilot cluster name (default `senba-pareto-bench`)
