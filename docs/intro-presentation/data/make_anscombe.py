# /// script
# requires-python = ">=3.12"
# dependencies = ["matplotlib", "numpy"]
# ///
"""Anscombe's quartet (Anscombe 1973) for the deck: four datasets, same summary statistics.

Writes public/anscombe.png and prints the statistics the slide quotes.
Run: uv run docs/intro-presentation/data/make_anscombe.py
"""

from pathlib import Path

import matplotlib

matplotlib.use("Agg")
import matplotlib.pyplot as plt
import numpy as np

X = [10, 8, 13, 9, 11, 14, 6, 4, 12, 7, 5]
QUARTET = {
    "I": (X, [8.04, 6.95, 7.58, 8.81, 8.33, 9.96, 7.24, 4.26, 10.84, 4.82, 5.68]),
    "II": (X, [9.14, 8.14, 8.74, 8.77, 9.26, 8.10, 6.13, 3.10, 9.13, 7.26, 4.74]),
    "III": (X, [7.46, 6.77, 12.74, 7.11, 7.81, 8.84, 6.08, 5.39, 8.15, 6.42, 5.73]),
    "IV": ([8, 8, 8, 8, 8, 8, 8, 19, 8, 8, 8],
           [6.58, 5.76, 7.71, 8.84, 8.47, 7.04, 5.25, 12.50, 5.56, 7.91, 6.89]),
}


def main() -> None:
    out = Path(__file__).resolve().parent.parent / "public" / "anscombe.png"
    fig, axes = plt.subplots(1, 4, figsize=(12, 3.2), sharex=True, sharey=True)
    for ax, (name, (x, y)) in zip(axes, QUARTET.items()):
        x, y = np.asarray(x, float), np.asarray(y, float)
        slope, icept = np.polyfit(x, y, 1)
        print(f"{name}: mean x={x.mean():.2f} y={y.mean():.2f} var x={x.var(ddof=1):.2f} "
              f"y={y.var(ddof=1):.2f} r={np.corrcoef(x, y)[0, 1]:.3f} fit y={icept:.2f}+{slope:.3f}x")
        ax.scatter(x, y, s=28, color="#1f4e79")
        xs = np.array([3, 20])
        ax.plot(xs, icept + slope * xs, color="#c81e12", lw=1.2)
        ax.set_title(name, fontsize=12)
        ax.set_xlim(2, 20)
        ax.set_ylim(2, 14)
        ax.grid(alpha=0.3)
        for s in ("top", "right"):
            ax.spines[s].set_visible(False)
    fig.tight_layout()
    fig.savefig(out, dpi=160, facecolor="white")
    print(f"wrote {out}")


if __name__ == "__main__":
    main()
