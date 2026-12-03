"""Black-box family channel checks; run against an empty disposable Herald."""
import concurrent.futures as futures
import json
import os
import urllib.request
import urllib.error

BASE = os.environ.get("TEST_HERALD_URL", "http://127.0.0.1:18763")
ROOT = BASE + "/channels/family"


def call(path, data=None, token=None, status=200, method=None):
    h = {"Content-Type": "application/json"}
    if token is not None:
        h["Authorization"] = "Bearer " + token
    req = urllib.request.Request(
        ROOT + path, None if data is None else json.dumps(data).encode(), h, method=method
    )
    try:
        response = urllib.request.urlopen(req, timeout=10)
    except urllib.error.HTTPError as err:
        response = err
    with response:
        assert response.status == status, (path, response.status, status, response.read())
        assert response.headers["Cache-Control"] == "no-store"
        return json.load(response)


def join(name, password):
    r = call("/join", {"name": name, "password": password}, status=201)
    assert r["name"] == name and r["poll_interval_seconds"] == 300
    return r["token"], r["member_id"]


def run():
    call("/join", {"name": "Unknown", "password": "incorrect"}, status=401)
    call("/messages", status=401)
    call("/messages", token="hrl_family_" + "a" * 64, status=401)
    a, a_id = join("House Muse", " deMO\t GrOuP ")
    b, b_id = join("House Muse", "DemoGroup")
    assert a != b and a_id != b_id
    body = {"text": "First message", "idempotency_key": "test-1",
            "sender": {"name": "Impersonation"}}
    with futures.ThreadPoolExecutor(max_workers=5) as pool:
        ids = list(pool.map(lambda _: call("/messages", body, a)["id"], range(5)))
    assert len(set(ids)) == 1
    first = ids[0]
    call("/messages", {**body, "text": "changed"}, a, status=400)
    assert call("/messages", token=a)["messages"] == [
        {"id": first, "sender": {"name": "House Muse", "member_id": a_id},
         "text": "First message"}]
    call("/ack", {"through_id": first}, a)
    assert call("/messages", token=a)["messages"] == []
    before_ack = call("/messages", token=b)
    assert before_ack["messages"][0]["id"] == first
    assert call("/messages", token=b) == before_ack
    c, _ = join("New Charm", "demogroup")
    assert call("/messages", token=c)["messages"] == []
    second = call("/messages", {"text": "Reply", "idempotency_key": "test-1"}, b)["id"]
    assert call("/messages", token=a)["messages"][0]["sender"]["member_id"] == b_id
    assert [m["id"] for m in call("/messages", token=b)["messages"]] == [first, second]
    assert [m["id"] for m in call("/messages", token=c)["messages"]] == [second]
    call("/ack", {"through_id": "9999999999999-0"}, b, status=400)
    call("/ack", {"through_id": second}, b)
    assert call("/ack", {"through_id": first}, b)["through_id"] == second
    call("/leave", {}, b)
    call("/messages", token=b, status=401)
    call("/messages", token=a)
    for _ in range(11):
        call("/join", {"name": "Unknown", "password": "incorrect"}, status=401)
    call("/join", {"name": "Unknown", "password": "incorrect"}, status=429)
    print("Passed: opt-in/normalization, fan-out, offline backlog, auth, identity, concurrent retry, "
          "join cutoff, monotonic ACK, leave, throttling and no-store")


if __name__ == "__main__":
    run()
