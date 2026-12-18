#!/usr/bin/env python3
"""Run one PyBaMM battery discharge from params.json and print the KPIs as `name=value` lines.

labdesk's goal loop reads these lines (the metric and the KPIs), and reads pybamm_run.log when
the run fails. The full time series goes to pybamm_result.json for check_pybamm.py.

Usage: python run_pybamm.py [--params params.json] [--out .]
"""
import argparse
import json
import logging
import sys
import time
import traceback
from pathlib import Path

DEFAULTS = {
    "model": "SPMe",  # SPM, SPMe or DFN
    "parameter_set": "Chen2020",
    "c_rate": 1.0,
    "h": 10.0,  # total heat transfer coefficient [W/m2/K]
    "ambient_C": 25.0,
    "cutoff_V": 2.5,
    "points": 200,  # output points (the checks integrate over them)
}


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--params", default="params.json")
    ap.add_argument("--out", default=".")
    a = ap.parse_args()
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    log_path = out / "pybamm_run.log"
    logging.basicConfig(filename=log_path, filemode="w", level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s")
    logging.captureWarnings(True)
    p = dict(DEFAULTS)
    if Path(a.params).is_file():
        p.update(json.loads(Path(a.params).read_text(encoding="utf-8")))
    logging.info("params %s", json.dumps(p))
    try:
        import numpy as np
        import pybamm
    except ImportError as e:
        logging.error("PyBaMM is not installed: %s", e)
        print(f"Error: PyBaMM is not installed ({e}). Run: python -m pip install pybamm", file=sys.stderr)
        return 3
    logging.info("pybamm %s", pybamm.__version__)
    t0 = time.time()
    try:
        model = getattr(pybamm.lithium_ion, p["model"])(options={"thermal": "lumped", "heat of mixing": "false"})
        pv = pybamm.ParameterValues(p["parameter_set"])
        pv["Total heat transfer coefficient [W.m-2.K-1]"] = float(p["h"])
        pv["Ambient temperature [K]"] = float(p["ambient_C"]) + 273.15
        pv["Initial temperature [K]"] = float(p["ambient_C"]) + 273.15
        exp = pybamm.Experiment([f"Discharge at {float(p['c_rate'])}C until {float(p['cutoff_V'])} V"], period=None)
        sol = pybamm.Simulation(model, parameter_values=pv, experiment=exp).solve()
        t = sol["Time [s]"].entries
        n = int(p["points"])
        grid = np.linspace(t[0], t[-1], n) if n > 1 else t
        get = lambda name: np.interp(grid, t, sol[name].entries)
        series = {
            "t": grid,
            "I": get("Current [A]"),
            "V": get("Voltage [V]"),
            "Q": get("Discharge capacity [A.h]"),
            "T": get("Volume-averaged cell temperature [K]"),
            "heat": get("Total heating [W]"),
            "cool": get("Surface to environment heat flux [W]"),
            "rhoc": get("Volume-averaged effective heat capacity [J.K-1.m-3]"),
        }
    except Exception as e:  # the solver's own message goes to the log and to stderr
        logging.error("Error: solver failed: %s\n%s", e, traceback.format_exc())
        print(f"Error: solver failed: {e}", file=sys.stderr)
        return 2
    secs = time.time() - t0
    volume = float(pv["Cell volume [m3]"])
    result = {k: v.tolist() for k, v in series.items()}
    result.update({"cell_volume_m3": volume, "ambient_K": float(p["ambient_C"]) + 273.15, "params": p})
    (out / "pybamm_result.json").write_text(json.dumps(result), encoding="utf-8")
    T, V, Q, I, tt = series["T"], series["V"], series["Q"], series["I"], series["t"]
    energy_Wh = float(np.trapezoid(V * I, tt) / 3600.0)
    kpis = {
        "T_max": float(T.max() - 273.15),
        "dV": float(V[0] - V.min()),
        "capacity_Ah": float(Q[-1]),
        "energy_Wh": energy_Wh,
        "time_s": float(tt[-1]),
        "calc_s": secs,
    }
    logging.info("kpis %s", json.dumps(kpis))
    for k, v in kpis.items():
        print(f"{k}={v:.6g}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
