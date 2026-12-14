import json
from tests.messaging_support import MessagingCase


class MessagingDelivery(MessagingCase):
    def test_overlapping_replies_only_one_wins(self):
        a, b = self.screen("a"), self.screen("b")
        result = a.call("send_message", to=b.id, subject="s", text="x")
        msg = self.accept(b)
        args = dict(thread=result["thread"], to_message=msg["message"], kind="answer", text="first")
        b.write(method="reply", params=args)
        b.write(method="reply", params={**args, "text": "second"})
        self.assertEqual(b.read()["status"], "accepted")
        self.assertIn("error", b.read())
        self.assertEqual(self.accept(a)["text"], "first")

    def test_concurrent_deliveries_require_the_right_screen_and_message(self):
        a, b, c = self.screen("a"), self.screen("b"), self.screen("c")
        first = a.call("send_message", to=b.id, subject="s", text="first")
        second = a.call("send_message", to=c.id, subject="s", text="second")
        self.assertEqual(c.read()["message"], second["message"])
        self.assertIn("error", c.call("ready", message=first["message"]))
        self.assertEqual(c.call("ready", message=second["message"])["text"], "second")
        self.assertEqual(c.call("delivered", message=second["message"])["delivery"], "delivered")
        self.assertIn("error", c.call("delivered", message=second["message"]))
        self.assertEqual(self.accept(b)["text"], "first")

    def test_pre_handoff_close_cancels_offer(self):
        a, b = self.screen("a"), self.screen("b")
        result = a.call("send_message", to=b.id, subject="s", text="x")
        offer = b.read()
        self.assertNotIn("text", offer)
        a.write(method="thread_control", params={"thread": result["thread"], "action": "close"})
        self.assertEqual(b.read()["delivery"], "undelivered")
        self.assertIn("error", b.call("ready", message=offer["message"]))

    def test_undo_race_after_handoff(self):
        a, b = self.screen("a"), self.screen("b")
        for action, delivery in [("delivered", "delivered"), ("unknown", "unknown")]:
            result = a.call("send_message", to=b.id, subject="s", text="x")
            offer = b.read()
            b.write(method="ready", params={"message": offer["message"]})
            self.assertEqual(b.read()["text"], "x")
            b.call("availability", undo=True)
            self.assertEqual(a.call("peers")["items"], [])
            b.write(method=action, params={"message": offer["message"]})
            self.assertEqual(b.read()["delivery"], delivery)
            if action == "unknown":
                self.assertEqual(a.read()["state"], "closed")
            self.assertEqual(a.call("thread_status", thread=result["thread"])["delivery"], delivery)
            b.call("availability", undo=False)

    def test_lost_ack_and_close_before_reply(self):
        a, b = self.screen("a"), self.screen("b")
        result = a.call("send_message", to=b.id, subject="s", text="x")
        offer = b.read()
        b.write(method="ready", params={"message": offer["message"]})
        b.read()
        b.proc.stdin.close()
        notice = a.read()
        self.assertEqual((notice["state"], notice["delivery"]), ("closed", "unknown"))
        self.assertEqual(a.call("thread_status", thread=result["thread"])["delivery"], "unknown")

    def test_shared_thread_archive_and_delivery(self):
        a, b = self.screen("a"), self.screen("b", self.root)
        result = a.call("send_message", to=b.id, subject="topic", text="proposal")
        self.assertEqual(result["status"], "accepted")
        thread = result["thread"]
        offer = b.read()
        self.assertEqual(offer["message"], result["message"])
        b.write(method="ready", params={"message": offer["message"]})
        self.assertEqual(b.read()["text"], "proposal")
        b.write(method="delivered", params={"message": offer["message"]})
        self.assertEqual(b.read()["delivery"], "delivered")
        state = a.call("thread_status", thread=thread)
        self.assertEqual(state["next"], b.id)
        activity = state["activity_id"]
        client = self.connect()
        for path in [self.root, self.work]:
            page = client("activity", cwd=str(path), id=activity)
            self.assertEqual(page["items"][0]["text"], "proposal")
        self.assertEqual(self.run_cli("list").count(activity), 1)
        self.assertIn("proposal", self.run_cli("show", activity))
        preview = self.run_cli("prune", "--cwd", str(self.root))
        self.assertIn(str(self.work), preview)
        self.run_cli("prune", "--cwd", str(self.root), "--apply")
        reply = b.call("reply", thread=thread, to_message=offer["message"],
                       kind="question", text="next")
        self.assertEqual(reply["status"], "accepted")
        self.assertFalse(reply["recorded"])
        self.assertFalse(self.accept(a)["recorded"])
        self.assertEqual(client("activities")["locations"], [])

    def test_closed_thread_restricts_status_and_tracks_archive_removal(self):
        a, b, other = self.screen("a"), self.screen("b"), self.screen("other")
        thread = a.call("send_message", to=b.id, subject="s", text="proposal")["thread"]
        self.accept(b)
        a.write(method="thread_control", params={"thread": thread, "action": "close"})
        notice = b.read()
        self.assertEqual(notice["state"], "closed")
        self.assertIsNone(notice["next"])
        self.assertIn("error", other.call("thread_status", thread=thread))
        self.assertEqual(b.call("thread_status", thread=thread)["activity_id"], notice["activity_id"])
        self.run_cli("prune", "--id", notice["activity_id"], "--apply")
        status = b.call("thread_status", thread=thread)
        self.assertFalse(status["recorded"])
        self.assertIsNone(status["activity_id"])
        self.assertEqual(status["delivery"], "delivered")

    def test_same_location_live_archive(self):
        a, b = self.screen("a"), self.screen("b")
        client = self.connect()
        result = a.call("send_message", to=b.id, subject="in flight", text="first")
        key = a.call("thread_status", thread=result["thread"])["activity_id"]
        cwd = str(self.work)
        self.assertEqual(client("activities")["locations"], [cwd])
        self.assertEqual(client("activities", cwd=cwd)["items"][0]["id"], key)
        self.assertIn("first", self.run_cli("show", key))
        self.assertEqual(client("activity", cwd=cwd, id=key)["items"][0]["status"], "pending")
        self.assertEqual(json.loads(self.run_cli("prune", "--id", key, "--apply"))["running"], 1)
        self.assertEqual(self.accept(b)["text"], "first")
        self.assertEqual(client("activity", cwd=cwd, id=key)["items"][0]["status"], "delivered")

    def test_conclusion_before_limit(self):
        a, b = self.screen("a"), self.screen("b")
        thread = a.call("send_message", to=b.id, subject="s", text="start")["thread"]
        msg = self.accept(b)
        for kind in ["question", "answer"] * 3 + ["question", "conclusion"]:
            result = b.call("reply", thread=thread, to_message=msg["message"], kind=kind, text=kind)
            self.assertEqual(result["status"], "accepted")
            msg = self.accept(a)
            a, b = b, a
        self.assertEqual(a.read()["state"], "closed")
        self.assertEqual(b.read()["reason"], "conclusion")

    def test_rejected_delivery_discards_early_reply(self):
        a, b = self.screen("a"), self.screen("b")
        thread = a.call("send_message", to=b.id, subject="s", text="start")["thread"]
        offer = b.read()
        b.write(method="ready", params={"message": offer["message"]})
        msg = b.read()
        b.write(method="reply", params=dict(thread=thread, to_message=msg["message"],
                                           kind="answer", text="early"))
        b.write(method="reject", params={"message": msg["message"]})
        self.assertIn("error", b.read())
        self.assertEqual(a.read()["delivery"], "undelivered")

    def test_revert_before_handoff_is_undelivered(self):
        a, b = self.screen("a"), self.screen("b")
        result = a.call("send_message", to=b.id, subject="topic", text="proposal")
        offer = b.read()
        b.write(method="reject", params={"message": offer["message"], "reason": "undo"})
        notice = a.read()
        self.assertEqual(notice["thread"], result["thread"])
        self.assertEqual(notice["delivery"], "undelivered")
        self.assertEqual(notice["reason"], "undo")
        self.assertEqual(notice["state"], "closed")

    def test_decision_before_waiting_ack_keeps_original_reply_target(self):
        a, b = self.screen("a"), self.screen("b")
        proposal = a.call("send_message", to=b.id, subject="s", text="start")
        self.accept(b)
        target = dict(thread=proposal["thread"], to_message=proposal["message"])
        waiting = b.call("reply", **target, kind="waiting", text="need approval")
        self.assertEqual(a.read()["message"], waiting["message"])
        self.assertEqual(a.call("ready", message=waiting["message"])["kind"], "waiting")
        b.write(method="reply", params=dict(**target, kind="answer", text="decided"), tag="answer")
        b.write(method="thread_status", params={"thread": proposal["thread"]}, tag="barrier")
        self.assertEqual(b.read()["tag"], "barrier")
        self.assertEqual(a.call("delivered", message=waiting["message"])["state"], "waiting")
        self.assertEqual(b.read()["status"], "accepted")
        self.assertEqual(self.accept(a)["text"], "decided")

    def test_early_answer_and_waiting(self):
        a, b = self.screen("a"), self.screen("b")
        result = a.call("send_message", to=b.id, subject="s", text="start")
        thread = result["thread"]
        offer = b.read()
        b.write(method="ready", params={"message": offer["message"]})
        b.read()
        args = dict(thread=thread, to_message=offer["message"], text="wait", kind="waiting")
        b.write(method="reply", params=args)
        b.write(method="delivered", params={"message": offer["message"]})
        self.assertEqual(b.read()["delivery"], "delivered")
        self.assertEqual(b.read()["status"], "accepted")
        self.accept(a)
        self.assertIn("error", b.call("reply", **args))
        args["kind"] = "conclusion"
        self.assertEqual(b.call("reply", **args)["status"], "accepted")
        self.accept(a)
        self.assertEqual(a.read()["state"], "closed")
        self.assertEqual(b.read()["state"], "closed")
        self.assertIn("error", b.call("reply", **args))

    def test_close_during_handoff_is_unknown(self):
        a, b = self.screen("a"), self.screen("b")
        result = a.call("send_message", to=b.id, subject="s", text="start")
        offer = b.read()
        b.write(method="ready", params={"message": offer["message"]})
        b.read()
        a.write(method="thread_control", params={"thread": result["thread"], "action": "close"})
        self.assertEqual(b.read()["delivery"], "unknown")
        b.write(method="delivered", params={"message": offer["message"]})
        self.assertIn("error", b.read())
