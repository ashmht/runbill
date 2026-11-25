"""Exercise the same HTTP entry points as the bill explorer, using the built binary."""

import json
from pathlib import Path
import subprocess
import tempfile
import time
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen


def request(path, method="GET", data=None, headers=None):
    payload = json.dumps(data).encode() if data is not None else None
    req = Request("http://127.0.0.1:8080" + path, payload, headers or {}, method=method)
    try:
        with urlopen(req, timeout=2) as response:
            return response.status, response.read()
    except HTTPError as error:
        return error.code, error.read()


def exercise():
    headers = {"X-Runbill": "demo", "Prefer": "return=minimal"}
    assert request("/checkout", "POST")[0] == 403
    for path in ["/checkout", "/reserve/first", "/reprice"]:
        assert request(path, "POST", headers=headers)[0] == 204
    assert request("/reserve/second", "POST", headers=headers)[0] == 409
    usage = {"inputs": 17_000, "outputs": 12_000}
    for _ in range(2):
        assert request("/settle/first", "POST", usage, headers)[0] == 204
    assert request("/settle/first", "POST", {"inputs": 0, "outputs": 0}, headers)[0] == 409
    assert request("/settle/second", "POST", usage, headers)[0] == 409
    assert request("/settle/missing", "POST", usage, headers)[0] == 404
    assert request("/settle/first", "POST", {"inputs": -1, "outputs": 0}, headers)[0] == 422
    assert request("/settle/first", "POST", {"inputs": 1}, headers)[0] == 400
    state = json.loads(request("/state")[1])
    assert (state["reserved"], state["spent"], state["available"]) == (0, 530_000, 470_000)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        db = Path(directory) / "billing.sqlite"
        binary = "target/debug/runbill"
        server = subprocess.Popen([binary, db])
        try:
            for attempt in range(100):
                if server.poll() is not None:
                    raise RuntimeError("server exited during startup")
                try:
                    if request("/")[0] == 200:
                        break
                except URLError:
                    pass
                time.sleep(0.05)
            else:
                raise TimeoutError("server did not start")
            exercise()
        finally:
            server.terminate()
            server.wait(timeout=5)
        subprocess.run([binary, "--reconcile", db], check=True)
