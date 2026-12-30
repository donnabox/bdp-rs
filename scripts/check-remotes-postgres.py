"""Run the personal registry tests in a fresh socket-only PostgreSQL cluster."""
import os
from pathlib import Path
import subprocess
import tempfile


def run(*args, env=None):
    subprocess.run(args, check=True, env=env, cwd=Path(__file__).resolve().parents[1])


def main():
    with tempfile.TemporaryDirectory(prefix="bdp-remotes-", dir="/tmp") as root:
        data = root + "/data"
        run("initdb", "--no-locale", "-E", "UTF8", "-A", "trust", "-D", data)
        run("pg_ctl", "-D", data, "-l", root + "/server.log",
            "-o", f"-k {root} -h ''", "-w", "start")
        try:
            dsn = f"host={root} dbname=postgres port=5432"
            run("psql", "-X", dsn, "-v", "ON_ERROR_STOP=1", "-c",
                "CREATE ROLE registry_a LOGIN; CREATE ROLE registry_b LOGIN; CREATE ROLE registry_child LOGIN",
                "-f", "crates/bdp-remotes-postgres/src/remotes.sql", "-c",
                "GRANT SELECT,INSERT,UPDATE ON public.bdp_personal_remotes "
                "TO registry_a,registry_b,registry_child")
            env = dict(os.environ, BDP_REGISTRY_TEST_PG=dsn, BDP_REGISTRY_SOCKET=root, BDP_PG=dsn)
            run("cargo", "test", "--locked", "-p", "bdp-remotes-postgres",
                "--", "--include-ignored", env=env)
            run("cargo", "test", "--locked", "-p", "bdp-postgres", "--lib", env=env)
        finally:
            run("pg_ctl", "-D", data, "-m", "fast", "-w", "stop")


if __name__ == "__main__":
    main()
