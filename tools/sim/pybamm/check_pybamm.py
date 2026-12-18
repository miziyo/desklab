#!/usr/bin/env python3
"""Physics checks of a PyBaMM run (pybamm_result.json), one JSON line per check.

Usage: python check_pybamm.py [case] [--result pybamm_result.json]

case "" checks the run as it is. A broken case changes the stored series the way a bug in a
script would, so labdesk can see that the checks catch it:
  flip_current  the current sign flipped (charge no longer matches the capacity)
  double_heat   the heat source doubled (the energy balance no longer closes)
  time_scale    time read in minutes instead of seconds (both checks must fail)

Checks (limits and their basis are in SKILL.md):
  charge  |∫I dt / 3600 − ΔQ| / ΔQ                    < 0.5 %
  energy  |∫(ρc·V·dT/dt − (heat − cool)) dt| / ∫|heat| dt < 2 %
"""
import argparse
import json
import sys
from pathlib import Path

CHARGE_LIMIT = 0.005
ENERGY_LIMIT = 0.02


def line(name, value, limit):
    print(json.dumps({"name": name, "value": round(value, 6), "limit": limit, "ok": bool(value < limit)}))


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("case", nargs="?", default="")
    ap.add_argument("--result", default="pybamm_result.json")
    a = ap.parse_args()
    import numpy as np

    r = json.loads(Path(a.result).read_text(encoding="utf-8"))
    t, I, Q, T = (np.array(r[k]) for k in ("t", "I", "Q", "T"))
    heat, cool, rhoc = (np.array(r[k]) for k in ("heat", "cool", "rhoc"))
    if a.case == "flip_current":
        I = -I
    elif a.case == "double_heat":
        heat = 2 * heat
    elif a.case == "time_scale":
        t = t / 60.0
    elif a.case:
        print(f"Error: unknown case {a.case}", file=sys.stderr)
        return 2
    dq = Q[-1] - Q[0]
    charge = abs(np.trapezoid(I, t) / 3600.0 - dq) / max(abs(dq), 1e-12)
    dTdt = np.gradient(T, t)
    resid = np.trapezoid(rhoc * r["cell_volume_m3"] * dTdt - (heat - cool), t)
    energy = abs(resid) / max(np.trapezoid(np.abs(heat), t), 1e-12)
    line("charge", float(charge), CHARGE_LIMIT)
    line("energy", float(energy), ENERGY_LIMIT)
    return 0


if __name__ == "__main__":
    sys.exit(main())
