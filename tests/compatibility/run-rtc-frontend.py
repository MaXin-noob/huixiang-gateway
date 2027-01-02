"""Test locally installed original frontend sources. Does not install or contact vendors."""
from pathlib import Path
import os, subprocess, sys, tempfile
root = Path(__file__).resolve().parents[2]
front = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else root.parent / "前端"
candidates = sorted((front/"node_modules"/".pnpm").glob("esbuild@*/node_modules/esbuild/bin/esbuild"))
if not candidates:
    raise SystemExit("Local esbuild is required; no network install will be attempted.")
env = os.environ.copy()
for key in list(env):
    if key.upper().startswith(("HTTP_PROXY","HTTPS_PROXY","ALL_PROXY","NODE_USE_ENV_PROXY","KOTLIN_", "STAGE10_SYNTHETIC_")):
        env.pop(key)
env.update(CARGO_NET_OFFLINE="true", NO_PROXY="127.0.0.1,localhost")
with tempfile.TemporaryDirectory(prefix="rtc-original-") as directory:
    for name,key in [("gateway","STAGE4_FRONTEND_BUNDLE"),("weblive","STAGE10_WEBLIVE_BUNDLE")]:
        out = Path(directory)/(name+".mjs")
        shim=candidates[-1]
        with shim.open("rb") as f:
            cmd=["node",str(shim)] if f.read(2)==b"#!" else [str(shim)]
        subprocess.run(cmd+[str(front/"src"/(name+".ts")), "--bundle","--platform=node","--format=esm","--define:import.meta.env.DEV=true",'--define:import.meta.env.VITE_GATEWAY_ORIGIN=""',"--outfile="+str(out)],cwd=front,env=env,check=True)
        env[key]=str(out)
    subprocess.run(["cargo","test","--offline","--locked","-j","2","--test","rtc_stage10","original_frontend","--","--ignored","--nocapture"],env=env,cwd=root,check=True)
