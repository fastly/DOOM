"""Live tests: python3 tests/smoke.py https://<signaling-service>."""

import json
import secrets
import sys
import time
import unittest
from urllib.error import HTTPError
from urllib.request import Request, urlopen

BASE = sys.argv.pop(1).rstrip("/")
SDP = "v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n"


def request(path, method="GET", body=None, token=None, peer=None):
    headers = {"Origin": "https://nebula.justinliew.net"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    if peer:
        headers["X-Peer-Token"] = peer
    data = None
    if body is not None:
        data = json.dumps(body).encode()
        headers["Content-Type"] = "application/json"
    req = Request(BASE + path, data=data, method=method, headers=headers)
    try:
        response = urlopen(req, timeout=15)
    except HTTPError as error:
        response = error
    with response:
        return response.status, json.load(response)


class SignalingTests(unittest.TestCase):
    def test_room_roles_slot_claims_and_answer(self):
        room, host, invite, peer = [secrets.token_hex(16) for _ in range(4)]
        status, _ = request("/rooms", "POST", {
            "room": room, "host_token": host, "join_token": invite,
        })
        self.assertEqual(status, 201)
        path = f"/rooms/{room}"
        for _ in range(20):
            status, _ = request(path + "/offers", token=host)
            if status != 404:
                break
            time.sleep(0.5)
        self.assertEqual(status, 200)
        self.assertEqual(request(path + "/offers", token=invite)[0], 403)
        self.assertEqual(request(path + "/offers", token=secrets.token_hex(16))[0], 403)
        self.assertEqual(request(path + "/offers", "POST", {
            "peer_token": peer, "sdp": "invalid",
        }, invite)[0], 400)
        status, claim = request(path + "/offers", "POST", {"peer_token": peer, "sdp": SDP}, invite)
        self.assertIn(status, (200, 201))
        slot = claim["slot"]
        for _ in range(20):
            status, offers = request(path + "/offers", token=host)
            if offers.get("offers"):
                break
            time.sleep(0.5)
        self.assertEqual(offers["offers"][0]["peer_token"], peer)
        status, duplicate = request(path + "/offers", "POST", {"peer_token": peer, "sdp": SDP}, invite)
        self.assertEqual(status, 200)
        self.assertEqual(duplicate["slot"], slot)
        answer_path = path + f"/answers/{slot}"
        self.assertEqual(request(answer_path, token=invite, peer=secrets.token_hex(16))[0], 403)
        self.assertEqual(request(answer_path, "PUT", {"peer_token": peer, "sdp": SDP}, invite)[0], 403)
        self.assertEqual(request(answer_path, "PUT", {"peer_token": peer, "sdp": SDP}, host)[0], 200)
        for _ in range(20):
            status, answer = request(answer_path, token=invite, peer=peer)
            if status == 200:
                break
            self.assertEqual(status, 202)
            time.sleep(0.5)
        self.assertEqual(answer["sdp"], SDP)
        self.assertEqual(request(path + "/offers", "POST", {
            "peer_token": secrets.token_hex(16), "sdp": SDP + "x" * 32768,
        }, invite)[0], 413)


if __name__ == "__main__":
    unittest.main()
