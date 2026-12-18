---
name: pybamm-run
description: Run a PyBaMM lithium-ion discharge from params.json, print KPIs (T_max, dV, capacity_Ah, energy_Wh, time_s) as name=value lines, and check charge conservation and the energy balance. Use for battery simulations and for a labdesk /goal loop on a battery design.
---

# PyBaMM run and physics checks

Two scripts, both plain CLIs. They need Python 3 with `pybamm` (`python -m pip install pybamm`).

## Run

```
python run_pybamm.py [--params params.json] [--out .]
```

- `params.json` (all keys optional, see `params.example.json`): `model` (SPM, SPMe, DFN),
  `parameter_set` (Chen2020), `c_rate`, `h` (total heat transfer coefficient, W/m²/K),
  `ambient_C`, `cutoff_V`, `points` (output points, default 200).
- Prints one `name=value` line per KPI: `T_max` (°C), `dV` (V), `capacity_Ah`, `energy_Wh`,
  `time_s` (simulated), `calc_s` (wall time).
- Writes `pybamm_run.log` (params, PyBaMM version, solver errors with traceback) and
  `pybamm_result.json` (time series for the checks).
- Exit code 2: the solver failed (the message is in the log and on stderr). 3: PyBaMM missing.

## Checks

```
python check_pybamm.py [case]
```

One JSON line per check: `{"name", "value", "limit", "ok"}`. Empty case: the last run.

| check  | formula | limit | basis |
|--------|---------|-------|-------|
| charge | \|∫I dt/3600 − ΔQ\| / ΔQ | 0.5 % | PyBaMM gives 0.0 % on 200 points (Chen2020, 0.5–3C, SPMe and DFN, 2026-12-17); the limit only allows rounding |
| energy | \|∫(ρc·V·dT/dt − (heat − cool)) dt\| / ∫\|heat\| dt | 2 % | measured 0.002–0.3 % on the same runs (also 50 points); 2 % is about 6× the worst |

Broken cases (each must fail a check): `flip_current`, `double_heat`, `time_scale`.

## In a labdesk goal loop

Copy `run_pybamm.py`, `check_pybamm.py` and a `params.json` into the goal folder. The loop
changes `params.json`; the scripts stay locked. Example:

```
/goal 1C 방전에서 최고 온도 40도 이하로 에너지를 최대로
평가: python run_pybamm.py
폴더: <goal folder>
지표: energy_Wh 최대
잠금: run_pybamm.py, check_pybamm.py
로그: pybamm_run.log
버전: python -c "import pybamm; print('pybamm', pybamm.__version__)"
KPI: T_max<=40 C, dV, capacity_Ah, calc_s
검사: python check_pybamm.py {case}
망가진 사례: flip_current, double_heat, time_scale
```

labdesk then gives the agent only the error lines of `pybamm_run.log` when a run fails, refuses a
gain whose `T_max` goes above 40 °C, records every round in `labdesk-runs/r<round>/manifest.json`,
and turns the physics gate on only when the checks catch all three broken cases, pass the current
run, and two different models find them sound.
