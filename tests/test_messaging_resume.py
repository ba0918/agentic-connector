from tests.messaging_support import MessagingCase


class MessagingResume(MessagingCase):
    def test_disconnect_invalidates_pending_resume(self):
        for initial in ("paused", "disconnected"):
            with self.subTest(initial=initial):
                a, b = self.screen(initial), self.screen(initial + "-next")
                thread, msg = self.pause_at_limit(a, b)

                def reconnect(screen):
                    screen.proc.stdin.close()
                    self.assertEqual(b.read()["state"], "disconnected")
                    back = self.screen(initial, proof=screen.proof)
                    self.assertEqual(back.id, screen.id)
                    return back

                if initial == "disconnected":
                    a = reconnect(a)
                b.write(method="thread_control", params={"thread": thread, "action": "resume"})
                check = b.read()
                a = reconnect(a)
                b.write(method="verified", params={"challenge": check["challenge"], "active": True})
                result = b.read()
                status = a.call("thread_status", thread=thread)
                self.assertEqual(status["state"], "disconnected")
                self.assertIn("error", result)
                self.assertEqual(b.resume(thread, b)["state"], "open")
                self.assertEqual(b.notification["to_message"], msg["message"])

    def test_reply_before_resume_acknowledgement(self):
        for outcome in ("delivered", "reject", "unknown", "close"):
            with self.subTest(outcome=outcome):
                a, b = self.screen("a-" + outcome), self.screen("b-" + outcome)
                thread, msg = self.pause_at_limit(a, b)
                a.write(method="thread_control", params={"thread": thread, "action": "resume"})
                b.write(method="verified", params={"challenge": b.read()["challenge"], "active": True})
                control = b.read()["control"]
                args = dict(thread=thread, to_message=msg["message"], kind="answer", text="early")
                b.write(method="reply", params=args, tag="reply")
                b.write(method="thread_status", params={"thread": thread}, tag="barrier")
                self.assertEqual(b.read()["tag"], "barrier")
                if outcome == "close":
                    b.write(method="thread_control", params={"thread": thread, "action": "close"})
                b.write(method="continued", params={"thread": thread, "control": control,
                                                     "status": "delivered" if outcome == "close" else outcome})
                result = a.read()
                reply = b.read()
                self.assertEqual(reply["tag"], "reply")
                if outcome == "delivered":
                    self.assertEqual(result["state"], "open")
                    self.assertEqual(reply["status"], "accepted")
                    self.assertEqual(self.accept(a)["text"], "early")
                    self.assertEqual(a.call("thread_status", thread=thread)["next"], a.id)
                else:
                    self.assertIn("error", result)
                    self.assertIn("error", reply)
                    self.assertEqual(a.read()["message"], msg["message"])
                    self.assertEqual(a.call("thread_status", thread=thread)["message"], msg["message"])

    def test_resume_requires_notification_acceptance(self):
        a, b = self.screen("a"), self.screen("b")
        thread, _ = self.pause_at_limit(a, b)
        for outcome, delivery, state in (("reject", "undelivered", "paused"),
                                         ("unknown", "unknown", "closed")):
            a.write(method="thread_control", params={"thread": thread, "action": "resume"})
            b.write(method="verified", params={"challenge": b.read()["challenge"], "active": True})
            notification = b.read()
            self.assertEqual(b.call("thread_status", thread=thread)["state"], "paused")
            b.write(method="continued", params={"thread": thread, "control": notification["control"],
                                                "status": outcome})
            self.assertIn("error", a.read())
            for screen in (a, b):
                notice = screen.read()
                self.assertEqual((notice["resume_delivery"], notice["state"]), (delivery, state))
                self.assertEqual(notice["delivery"], "delivered")

    def test_pause_and_resume_only_by_parties(self):
        a, b, c = self.screen("a"), self.screen("b"), self.screen("c")
        thread, msg = self.pause_at_limit(a, b)
        self.assertIn("error", b.call("reply", thread=thread, to_message=msg["message"], kind="question", text="next"))
        self.assertIn("error", c.call("thread_control", thread=thread, action="resume"))
        b.proc.stdin.close()
        self.assertEqual(a.read()["state"], "disconnected")
        b = self.screen("b", proof=b.proof)
        self.assertIn("error", b.call("reply", thread=thread, to_message=msg["message"],
                                      kind="question", text="next"))
        self.assertIn("error", a.resume(thread, b, available=False))
        self.assertEqual(a.resume(thread, b)["state"], "open")
        self.assertEqual(b.notification["to"], b.id)
        for _ in range(8):
            b.call("reply", thread=thread, to_message=msg["message"], kind="answer", text="next")
            msg = self.accept(a)
            a, b = b, a
        self.assertEqual(a.read()["state"], "paused")
