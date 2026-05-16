#!/usr/bin/env python3
"""senba::concurrent (v0.4.0, r4-based) vs moka — concurrent-full-sweep.

Answers two questions:
  1. Does senba::concurrent scale well?
  2. Does it keep a competitive hit ratio while scaling?

Figures written to figures/:
  fig1_scaling_<source>_V<value>.png   Mops/s vs threads (absolute + shape).
  fig2_scale_factor.png                Scale factor T/T=1 distribution.
  fig3_pareto_T16.png                  HR vs Mops/s at T=16.
  fig4_hr_sanity_<source>.png          Per-workload HR per variant.

Run: uv run --project scripts python docs/benchmark/concurrent-full-sweep/plot.py
"""

from __future__ import annotations

import sys
from pathlib import Path

import matplotlib.pyplot as plt
import numpy as np
import pandas as pd
import seaborn as sns

HERE = Path(__file__).resolve().parent
DATA = HERE / "data" / "results.csv"
FIG = HERE / "figures"
FIG.mkdir(exist_ok=True)

VARIANTS = ["senba_concurrent", "moka"]
PALETTE = {"senba_concurrent": "#2ca02c", "moka": "#ff7f0e"}


def load() -> pd.DataFrame:
    if not DATA.exists():
        sys.exit(f"missing {DATA}; run run.sh first")
    df = pd.read_csv(DATA)
    if df.empty:
        sys.exit("results.csv has no data rows")
    # `--source zipf` leaves workload_param blank; use the skew as the label so
    # zipf cells survive groupby and are distinguishable per skew.
    mask = df["workload_param"].isna() | (df["workload_param"] == "")
    df.loc[mask, "workload_param"] = "zipf-s" + df.loc[mask, "skew"].astype(str)
    df = df[df["variant"].isin(VARIANTS)].copy()
    # Trace-based sources (ARC, twitter-yang) have no canonical read/write
    # split — the replay protocol is GetOrInsert per line (mokabench default,
    # matches ARC paper). Drop synthetic `read-heavy` rows for those sources;
    # keep both mixes for the fully-synthetic zipf workload.
    trace_sources = {"arc", "twitter-yang"}
    df = df[~(df["source"].isin(trace_sources) & (df["op_mix"] == "read-heavy"))]
    return df


# ---------------------------------------------------------------------------
# Figure 1 — Mops/s vs threads, aggregated per source. Per-workload lines are
# drawn thin and translucent; the per-variant median across the source's
# workloads is overlaid bold. Captures absolute throughput, scaling shape, and
# spread across workloads in one readable view.
# ---------------------------------------------------------------------------
def fig1_scaling(df: pd.DataFrame) -> None:
    cell_keys = ["variant", "source", "workload_param", "op_mix", "value", "threads"]
    per_wl = df.groupby(cell_keys, as_index=False)["aggregate_mops"].mean()
    sources = ["zipf", "twitter-yang", "arc"]
    op_mixes = ["gim", "read-heavy", "trace-op"]
    ts_all = sorted(per_wl["threads"].unique())

    for value in sorted(per_wl["value"].unique()):
        vsub = per_wl[per_wl["value"] == value]
        fig, axes = plt.subplots(
            len(sources), len(op_mixes),
            figsize=(4.8 * len(op_mixes), 3.0 * len(sources)),
            sharex=True, sharey=False, squeeze=False,
        )
        for i, src in enumerate(sources):
            for j, mix in enumerate(op_mixes):
                ax = axes[i, j]
                cell = vsub[(vsub["source"] == src) & (vsub["op_mix"] == mix)]
                if cell.empty:
                    ax.set_visible(False)
                    continue
                # Thin per-workload lines (each workload contributes one line
                # per variant).
                for variant in VARIANTS:
                    vcell = cell[cell["variant"] == variant]
                    for _wl, wsub in vcell.groupby("workload_param"):
                        wsub = wsub.sort_values("threads")
                        ax.plot(wsub["threads"], wsub["aggregate_mops"],
                                color=PALETTE[variant], alpha=0.18, linewidth=0.8)
                # Bold median line per variant.
                med = (cell.groupby(["variant", "threads"], as_index=False)
                           ["aggregate_mops"].median())
                for variant in VARIANTS:
                    m = med[med["variant"] == variant].sort_values("threads")
                    if m.empty:
                        continue
                    ax.plot(m["threads"], m["aggregate_mops"],
                            color=PALETTE[variant], linewidth=2.2,
                            marker="o", markersize=5,
                            label=f"{variant} (median)")
                # Ideal linear reference anchored at senba T=1 median.
                base = med[(med["variant"] == "senba_concurrent")
                           & (med["threads"] == 1)]["aggregate_mops"]
                if not base.empty:
                    b = float(base.iloc[0])
                    ts = np.array(ts_all, dtype=float)
                    ax.plot(ts, b * ts, color="grey", linestyle=":",
                            linewidth=0.9, label="ideal ×T (senba T=1)")
                ax.set_xscale("log")
                ax.set_yscale("log")
                ax.set_xticks(ts_all)
                ax.set_xticklabels([str(t) for t in ts_all])
                ax.grid(alpha=0.3, which="both")
                ax.set_title(f"source={src}, op_mix={mix}")
                if i == len(sources) - 1:
                    ax.set_xlabel("threads (log)")
                if j == 0:
                    ax.set_ylabel("Mops/s (log)")
                if i == 0 and j == 0:
                    ax.legend(loc="best", fontsize=7, frameon=False)
        fig.suptitle(
            f"Scaling per source — V={value} "
            "(thin = per-workload, bold = source median, dotted = ideal ×T)",
            fontsize=11,
        )
        fig.tight_layout()
        out = FIG / f"fig1_scaling_V{value}.png"
        fig.savefig(out, dpi=130, bbox_inches="tight")
        plt.close(fig)
        print(f"wrote {out}", file=sys.stderr)


# ---------------------------------------------------------------------------
# Figure 2 — distribution of scale factor T/T=1 across all cells.
# ---------------------------------------------------------------------------
def fig2_scale_factor(df: pd.DataFrame) -> None:
    keys = ["variant", "source", "workload_param", "op_mix", "value", "threads"]
    grouped = df.groupby(keys, as_index=False)["aggregate_mops"].mean()
    base = (
        grouped[grouped["threads"] == 1]
        .rename(columns={"aggregate_mops": "base_mops"})
        .drop(columns=["threads"])
    )
    merged = grouped.merge(base, on=["variant", "source", "workload_param", "op_mix", "value"])
    merged = merged[merged["threads"] > 1].copy()
    merged["scale"] = merged["aggregate_mops"] / merged["base_mops"]

    g = sns.FacetGrid(
        merged,
        row="op_mix",
        col="value",
        height=3.0,
        aspect=1.4,
        sharey=True,
        margin_titles=True,
    )

    def _draw(data, **_kw):
        ax = plt.gca()
        sns.stripplot(
            data=data, x="threads", y="scale", hue="variant",
            order=[4, 8, 16], hue_order=VARIANTS, palette=PALETTE,
            dodge=True, alpha=0.45, size=3.2, jitter=0.22, ax=ax,
            legend=False,
        )
        sns.pointplot(
            data=data, x="threads", y="scale", hue="variant",
            order=[4, 8, 16], hue_order=VARIANTS, palette=PALETTE,
            dodge=0.35, estimator="median", errorbar=("pi", 50),
            markers="D", linestyles="", ax=ax, legend=False,
        )
        for t_idx, t in enumerate([4, 8, 16]):
            ax.hlines(t, t_idx - 0.4, t_idx + 0.4,
                      colors="grey", linestyles=":", linewidth=0.9)
        ax.set_ylabel("Mops/s(T) / Mops/s(T=1)")
        ax.grid(axis="y", alpha=0.3)

    g.map_dataframe(_draw)
    # Manual legend (stripplot/pointplot legends are suppressed).
    handles = [plt.Line2D([0], [0], marker="o", color=PALETTE[v], linestyle="", label=v)
               for v in VARIANTS]
    handles.append(plt.Line2D([0], [0], color="grey", linestyle=":", label="ideal (×T)"))
    g.figure.legend(handles=handles, loc="upper center", ncol=3,
                    bbox_to_anchor=(0.5, 1.03), frameon=False)
    g.set_titles(row_template="op_mix={row_name}", col_template="V={col_name}")
    g.figure.suptitle("Scale factor distribution across cells (median + 50% interval)",
                      y=1.08, fontsize=11)
    out = FIG / "fig2_scale_factor.png"
    g.figure.savefig(out, dpi=130, bbox_inches="tight")
    plt.close(g.figure)
    print(f"wrote {out}", file=sys.stderr)


# ---------------------------------------------------------------------------
# Figure 3 — Pareto: hit ratio vs Mops/s at T=16, point per workload.
# ---------------------------------------------------------------------------
def fig3_pareto_t16(df: pd.DataFrame) -> None:
    sub = df[df["threads"] == 16].copy()
    keys = ["variant", "source", "workload_param", "op_mix", "value"]
    agg = sub.groupby(keys, as_index=False).agg(
        mops=("aggregate_mops", "mean"),
        hr=("hit_ratio", "mean"),
    )
    # Use seaborn's native hue mapping + auto legend so legend colors are
    # guaranteed to match the scatter colors (no hand-built Line2D handles).
    g = sns.relplot(
        data=agg,
        kind="scatter",
        x="hr", y="mops",
        hue="variant", hue_order=VARIANTS, palette=PALETTE,
        row="value", col="op_mix",
        marker="x", s=70, alpha=0.5, linewidth=1.3,
        height=3.4, aspect=1.25,
        facet_kws={"sharex": False, "sharey": False, "margin_titles": True},
    )
    for ax in g.axes.flat:
        ax.set_yscale("log")
        ax.grid(alpha=0.3, which="both")
        ax.set_xlabel("hit ratio")
        ax.set_ylabel("Mops/s (T=16, log)")
    g.set_titles(row_template="V={row_name}", col_template="op_mix={col_name}")
    sns.move_legend(g, "upper center", bbox_to_anchor=(0.5, 1.05),
                    ncol=len(VARIANTS), frameon=False, title=None)
    g.figure.suptitle("HR vs throughput Pareto at T=16 (upper-right = better, log y)",
                      y=1.1, fontsize=11)
    out = FIG / "fig3_pareto_T16.png"
    g.figure.savefig(out, dpi=130, bbox_inches="tight")
    plt.close(g.figure)
    print(f"wrote {out}", file=sys.stderr)


# ---------------------------------------------------------------------------
# Figure 4 — HR sanity: variants must land at similar hit ratios per workload.
# ---------------------------------------------------------------------------
def fig4_hr_sanity(df: pd.DataFrame) -> None:
    keys = ["variant", "source", "workload_param", "op_mix", "value"]
    agg = df.groupby(keys, as_index=False)["hit_ratio"].mean()
    for source, sub in agg.groupby("source"):
        workloads = sorted(sub["workload_param"].unique())
        n = len(workloads)
        height = max(3.0, 0.25 * n + 1.5)
        fig, axes = plt.subplots(1, 2, figsize=(11, height), sharey=True)
        for ax, value in zip(axes, ["u64", "string"]):
            cell = sub[sub["value"] == value]
            if cell.empty:
                ax.set_title(f"V={value} (no data)")
                continue
            sns.barplot(
                data=cell, y="workload_param", x="hit_ratio",
                hue="variant", hue_order=VARIANTS, palette=PALETTE,
                order=workloads, orient="h", ax=ax,
                errorbar=None,
            )
            ax.set_title(f"V={value}")
            ax.set_xlabel("hit ratio")
            ax.set_ylabel("workload" if value == "u64" else "")
            ax.set_xlim(0, 1)
            ax.grid(axis="x", alpha=0.3)
            if ax is not axes[0]:
                ax.legend_.remove() if ax.legend_ else None
        fig.suptitle(f"Hit ratio per workload — source={source} "
                     "(averaged across op_mix × T)", fontsize=11)
        fig.tight_layout()
        out = FIG / f"fig4_hr_sanity_{source}.png"
        fig.savefig(out, dpi=130, bbox_inches="tight")
        plt.close(fig)
        print(f"wrote {out}", file=sys.stderr)


def main() -> None:
    sns.set_theme(style="whitegrid", context="notebook")
    df = load()
    fig1_scaling(df)
    fig2_scale_factor(df)
    fig3_pareto_t16(df)
    fig4_hr_sanity(df)


if __name__ == "__main__":
    main()
