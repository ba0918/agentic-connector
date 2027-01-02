import os
import fcntl
import base64
import json
import pty
import select
import signal
import socket
import ssl
import subprocess
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from tests.messaging_support import MessagingCase


class Network(MessagingCase):
    def setUp(self):
        super().setUp()
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            self.address = f"127.0.0.1:{s.getsockname()[1]}"
        self.start = ["hub", "start", "--listen", self.address, "--name", "desk"]

    def machine(self, name):
        self.env["HOME"] = str(self.root / name)
        self.env["XDG_CONFIG_HOME"] = str(self.root / name / ".config")
        passwd = self.root / f"passwd-{name}"
        passwd.write_text((self.root / "passwd").read_text().replace(
            f"{self.root}/account", f"{self.root}/{name}/account"))
        self.sandbox[self.sandbox.index("/etc/passwd")-1] = str(passwd)
        return self.root / name / ".config/agentic-connector/network"

    def command(self, *args, data="", success=True):
        p = subprocess.run(self.sandbox + self.cli + list(args), cwd=self.work, env=self.env,
                           text=True, input=data, capture_output=True)
        self.assertEqual(p.returncode == 0, success, p.stderr)
        return p.stdout + p.stderr

    def launch(self, consent="yes\n"):
        self.machine("desk")
        p = subprocess.Popen(self.sandbox + self.cli + self.start, cwd=self.work, env=self.env,
                             stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, start_new_session=True)
        self.addCleanup(p.stdout.close)
        self.addCleanup(p.wait)
        self.addCleanup(self.stop, p)
        p.stdin.write(consent)
        p.stdin.close()
        self.assertEqual(p.stdout.readline().strip(), f"Hub: {self.address} (desk)")
        return p

    def stop(self, p):
        if p.poll() is None:
            os.killpg(p.pid, signal.SIGTERM)
            p.wait()
        p.stdout.read()

    def invite(self, name):
        self.machine("desk")
        output = self.run_cli("hub", "invite", name)
        self.assertTrue(output.startswith("Invitation: "))
        return output.removeprefix("Invitation: ") + "\n"

    def join(self, name):
        invitation = self.invite(name)
        path = self.machine(name)
        result = self.command("network", "join", data=invitation + "yes\n")
        self.assertIn(f"Registered: {name}", result)
        self.assertNotIn(invitation.strip(), result)
        return path

    def test_consent_registration_restart_and_revocation(self):
        desk = self.machine("desk")
        prompt = self.command(*self.start, data="no\n", success=False)
        self.assertIn("All registered machines", prompt)
        self.assertIn("titles and absolute paths", prompt)
        self.assertIn("The Hub can read", prompt)
        self.assertIn("Do you agree? [yes/no]", prompt)
        self.assertFalse((desk / "hub.json").exists())
        hub = self.launch()
        self.command(*self.start, success=False)
        invitation = self.invite("phone")
        self.command("hub", "invite", "phone", success=False)
        phone = self.machine("phone")
        self.command("network", "join", data=invitation+"no\n", success=False)
        self.assertFalse((phone / "node.json").exists())
        self.command("network", "join", data=invitation+"yes\n")
        for path in [phone / "node.json", desk / "hub.json"]:
            self.assertEqual(path.stat().st_mode & 0o777, 0o600)
        self.machine("other")
        self.command("network", "join", data=invitation+"yes\n", success=False)
        self.stop(hub)
        self.launch("")
        self.machine("phone")
        self.assertIn(" connected", self.run_cli("network", "status"))
        self.machine("desk")
        self.run_cli("hub", "revoke", "phone")
        self.machine("phone")
        revoked = self.run_cli("network", "status")
        self.assertNotIn(" connected",revoked)
        self.run_cli("network", "leave")
        self.assertNotEqual(revoked,self.run_cli("network","status"))
        self.assertFalse((phone / "node.json").exists())

    def test_unavailable_address_does_not_configure_or_publish(self):
        desk=self.machine("desk")
        with socket.socket() as occupied:
            occupied.bind(("127.0.0.1",int(self.address.split(":")[1])))
            occupied.listen()
            self.command(*self.start,data="yes\n",success=False)
            self.assertFalse((desk/"hub.json").exists())
        self.assertNotIn(" connected",self.run_cli("network","status"))

    def test_registration_storage_conflict_survives_failed_join(self):
        self.launch()
        invitation=self.invite("phone")
        directory=self.machine("phone")
        directory.mkdir(mode=0o700,parents=True)
        node=directory/"node.json"
        node.symlink_to("missing")
        self.command("network","join",data=invitation+"yes\n",success=False)
        self.assertTrue(node.is_symlink())

    def test_status_identifies_which_relay_owns_the_connection(self):
        self.launch()
        desk=self.screen("desk")
        original=self.join("phone")/"node.json"
        self.screen("first")
        self.find(desk,"phone")
        self.assertIn(f"Hub: {self.address} connected",self.run_cli("network","status"))
        copy=self.machine("duplicate")
        copy.mkdir(mode=0o700,parents=True)
        with open(os.open(copy/"node.json",os.O_CREAT|os.O_EXCL|os.O_WRONLY,0o600),"wb") as f:
            f.write(original.read_bytes())
        self.screen("second")
        self.assertNotIn(" connected",self.run_cli("network","status"))
        self.machine("phone")
        self.assertIn(f"Hub: {self.address} connected",self.run_cli("network","status"))

    def find(self, screen, machine):
        for _ in range(100):
            peers = screen.call("peers")["items"]
            for item in peers:
                if item.get("machine") == machine:
                    return item["id"]
            self.run_cli("network", "status")
        self.fail(f"Missing {machine}")

    def test_local_peers_above_input_limit_keeps_connection(self):
        self.machine("desk")
        caller=self.screen("caller")
        titles={}
        for name in ("a","b"):
            view=self.channel()
            params=self.signed(name,proof=name)
            params["title"]=name*(8<<20)
            titles[view.call("join",**params)["id"]]=params["title"]
        items=caller.call("peers")["items"]
        self.assertEqual({p["id"]:p["title"] for p in items},titles)
        self.assertIn("error",caller.call("thread_status",thread="absent"))

    def test_peers_identifies_caller_separately_from_destinations(self):
        self.launch()
        desk = self.channel("claude")
        desk.call("join", **self.signed("work", proof="desk-view", product="claude"))
        self.join("client")
        client = self.screen("work")
        for screen, own, other in [
            (desk, ("desk", "claude"), ("client", "opencode")),
            (client, ("client", "opencode"), ("desk", "claude")),
        ]:
            self.find(screen, other[0])
            listing = screen.call("peers")
            self.assertEqual(listing["self"], {"machine": own[0], "product": own[1]})
            self.assertEqual([(p["machine"], p["product"]) for p in listing["items"]], [other])
        self.run_cli("network", "leave")
        self.assertEqual(client.call("peers"), {"self": {"product": "opencode"}, "items": []})

    def test_route_and_record_at_each_endpoint(self):
        self.launch()
        hub = self.screen("same")
        self.join("phone")
        a = self.screen("same")
        self.join("tablet")
        b = self.screen("same", self.root)
        self.find(b, "desk")
        dest = self.find(a, "tablet")
        self.find(hub, "phone")
        self.find(hub, "tablet")
        msg = a.call("send_message", to=dest, subject="private-title", text="private-body")
        self.assertEqual(msg["status"], "accepted")
        key = msg["thread"]
        self.assertEqual(a.call("thread_status", thread=key)["delivery"], "pending")
        self.assertIn("error", hub.call("thread_control", thread=key, action="close"))
        data = self.accept(b)
        self.assertEqual(data["sender"]["machine"], "phone")
        self.assertEqual(data["to"], b.id)
        self.assertEqual(data["text"], "private-body")
        self.assertIn("error", a.call("reply", thread=key, to_message=msg["message"],
                                      kind="question", text="wrong"))
        self.assertEqual(b.call("reply", thread=key, to_message=msg["message"],
                                kind="answer", text="response")["status"], "accepted")
        self.assertEqual(self.accept(a)["text"], "response")
        self.assertEqual(a.call("thread_control", thread=key, action="close")["state"], "closed")
        for s in (a, b):
            self.assertEqual(s.read()["state"], "closed")
        ids = []
        for name, s, own, other in [("phone", a, self.work, self.root), ("tablet", b, self.root, self.work)]:
            self.machine(name)
            archive = s.call("thread_status", thread=key)["activity_id"]
            ids.append(archive)
            output = self.run_cli("show", archive)
            for value in ["private-body", "response", "phone", "tablet"]:
                self.assertIn(value, output)
            rpc = self.connect()
            self.assertEqual(rpc("activities")["locations"], [str(own)])
            self.assertEqual(rpc("activity", cwd=str(other), id=archive)["error"], "not_found")
            self.run_cli("prune", "--cwd", str(other), "--apply")
            self.assertEqual(len(rpc("activity", cwd=str(own), id=archive)["items"]), 2)
            self.run_cli("prune", "--id", archive, "--apply")
            self.assertFalse(s.call("thread_status", thread=key)["recorded"])
        self.assertNotEqual(*ids)
        self.machine("desk")
        self.assertEqual(self.run_cli("list"), "")
        for path in (self.root / "desk").rglob("*"):
            if path.is_file():
                self.assertNotIn(b"private-body", path.read_bytes())

    def test_join_deadline_includes_registry_lock_and_preserves_invitation(self):
        self.launch()
        invitation=self.invite("phone")
        invite=json.loads(base64.b64decode(invitation))
        directory=self.machine("desk")
        client=ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        client.load_verify_locations(cadata=json.loads((directory/"hub.json").read_text())["cert"])
        fd=os.open(directory,os.O_RDONLY|os.O_DIRECTORY)
        try:
            fcntl.flock(fd,fcntl.LOCK_EX)
            with socket.create_connection(("127.0.0.1",int(self.address.split(":")[1])),timeout=7) as raw:
                with client.wrap_socket(raw,server_hostname="agentic-connector") as channel:
                    request=json.dumps({"op":"join","name":"phone","secret":invite["secret"]}).encode()
                    channel.sendall(len(request).to_bytes(4,"big")+request)
                    self.assertEqual(channel.recv(1),b"")
        finally:
            os.close(fd)
        self.machine("phone")
        self.command("network","join",data=invitation+"yes\n")
        self.assertIn(" connected",self.run_cli("network","status"))

    def test_terminal_pin_expiry_and_concurrent_exchange(self):
        self.launch()
        invitation = self.invite("phone")
        data = json.loads(base64.b64decode(invitation))
        secret = data["secret"]
        data["pin"] = "invalid"
        bad = base64.b64encode(json.dumps(data).encode()).decode()
        self.machine("phone")
        result = self.command("network", "join", data=bad+"\nyes\n", success=False)
        self.assertNotIn(" connected",self.run_cli("network","status"))
        self.assertNotIn(secret, result)
        with ThreadPoolExecutor(max_workers=2) as pool:
            jobs = []
            for name in ["a", "b"]:
                self.machine(name)
                jobs.append(pool.submit(subprocess.run, self.sandbox+self.cli+["network", "join"],
                                        cwd=self.work, env=self.env.copy(), text=True, capture_output=True,
                                        input=invitation+"yes\n"))
            self.assertEqual(sum(j.result().returncode == 0 for j in jobs), 1)
            for job in jobs:
                self.assertNotIn(secret, job.result().stderr+job.result().stdout)
        invite = self.invite("expired")
        path = self.machine("desk") / "hub.json"
        c = json.loads(path.read_text())
        c["members"]["expired"]["expires"] = 1
        path.write_text(json.dumps(c))
        self.machine("phone")
        result = self.command("network", "join", data=invite+"yes\n", success=False)
        self.assertIn("hub revoke expired", result)
        invitation = self.invite("terminal")
        self.machine("terminal")
        master, slave = pty.openpty()
        self.addCleanup(os.close, master)
        self.addCleanup(os.close, slave)
        with subprocess.Popen(self.sandbox+self.cli+["network","join"], env=self.env, cwd=self.work,
                              stdin=slave, stdout=subprocess.PIPE, stderr=slave) as p:
            self.assertIn("Invitation:", os.read(master, 4096).decode())
            os.write(master, invitation.encode())
            output = b""
            while self.address.encode() not in output or b"terminal" not in output:
                output += os.read(master, 4096)
            self.assertNotIn(invitation.strip().encode(), output)
            os.write(master,b"yes\n")
            self.assertIn("Registered: terminal", p.communicate()[0].decode())

    def authenticated_channel(self,name):
        node=json.loads((self.join(name)/"node.json").read_text())
        client=ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        client.load_verify_locations(cadata=json.loads((self.machine("desk")/"hub.json").read_text())["cert"])
        raw=socket.socket()
        self.addCleanup(raw.close)
        raw.settimeout(3)
        raw.setsockopt(socket.SOL_SOCKET,socket.SO_RCVBUF,16384)
        raw.connect(("127.0.0.1",int(self.address.split(":")[1])))
        channel=client.wrap_socket(raw,server_hostname="agentic-connector")
        self.addCleanup(channel.close)
        self.send_frame(channel,{"op":"connect","name":name,"auth":node["auth"]})
        self.assertIn("epoch",self.receive_frame(channel))
        return channel

    @staticmethod
    def send_frame(channel,packet):
        data=json.dumps(packet).encode()
        channel.sendall(len(data).to_bytes(4,"big")+data)

    @staticmethod
    def receive_frame(channel):
        size=int.from_bytes(channel.recv(4),"big")
        data=bytearray()
        while len(data)<size:
            chunk=channel.recv(size-len(data))
            if not chunk:
                raise EOFError
            data.extend(chunk)
        return json.loads(data)

    def test_revoke_interrupts_incomplete_upload_before_first_snapshot(self):
        self.launch()
        phone=self.authenticated_channel("phone")
        phone.sendall((1000).to_bytes(4,"big")+b'{"peers":[')
        self.run_cli("hub","revoke","phone")
        self.assertEqual(phone.recv(1),b"")
        self.machine("phone")
        self.run_cli("network","leave")
        replacement=self.authenticated_channel("phone")
        self.send_frame(replacement,{"peers":[],"commands":[]})
        self.assertEqual(self.receive_frame(replacement)["peers"],[])

    def test_revoke_interrupts_blocked_download_and_preserves_other_updates(self):
        self.launch()
        source=self.authenticated_channel("source")
        phone=self.authenticated_channel("phone")
        small={"id":"b"*32,"product":"dsh","cwd":"/phone","title":"phone","views":{"view":1}}
        self.send_frame(phone,{"peers":[small],"commands":[]})
        self.receive_frame(phone)
        peer={"id":"a"*32,"product":"dsh","cwd":"/work","title":"x"*(5<<20),"views":{"view":1}}
        self.send_frame(source,{"peers":[peer],"commands":[]})
        self.assertEqual(self.receive_frame(source)["peers"][0]["machine"],"phone")
        self.send_frame(phone,{"peers":[small],"commands":[]})
        size=int.from_bytes(phone.recv(4),"big")
        self.assertGreater(size,5<<20)
        self.run_cli("hub","revoke","phone")
        # Keep the receive window closed until the Hub has removed the phone.
        peer["title"]="updated"
        for _ in range(50):
            self.send_frame(source,{"peers":[peer],"commands":[]})
            if not self.receive_frame(source)["peers"]:
                break
            time.sleep(0.01)
        else:
            self.fail("Revoked phone remained published")
        received=0
        try:
            while received<size and (chunk:=phone.recv(65536)):
                received+=len(chunk)
        except (ConnectionResetError,ssl.SSLEOFError):
            pass
        self.assertLess(received,size)
        observer=self.authenticated_channel("observer")
        self.send_frame(observer,{"peers":[],"commands":[]})
        self.assertEqual([p["title"] for p in self.receive_frame(observer)["peers"]],["updated"])

    def test_revoke_keeps_local_thread_and_replaces_published_id(self):
        self.launch()
        desk = self.screen("main")
        self.join("phone")
        a = self.screen("same")
        b = self.screen("second")
        key = a.call("send_message", to=b.id, subject="local", text="local")["thread"]
        self.accept(b)
        dest = self.find(a, "desk")
        old = self.find(desk, "phone")
        remote = a.call("send_message", to=dest, subject="remote", text="remote")
        self.accept(desk)
        self.machine("desk")
        self.run_cli("hub", "revoke", "phone")
        self.assertEqual(desk.read()["state"],"closed")
        self.assertIn("error", desk.call("send_message", to=old, subject="s",text="t"))
        self.machine("phone")
        self.assertNotIn(" connected",self.run_cli("network","status"))
        while a.read()["state"]!="closed":
            pass
        self.assertEqual(a.call("thread_status", thread=remote["thread"])["state"],"closed")
        self.run_cli("network","leave")
        self.join("phone")
        self.assertNotEqual(old,self.find(desk,"phone"))
        self.assertEqual(a.call("thread_status", thread=key)["next"], b.id)

    def test_no_resume_after_hub_restart_and_offline_leave(self):
        service = self.launch()
        desk = self.screen("main")
        self.join("phone")
        phone = self.screen("same")
        key = desk.call("send_message",to=self.find(desk,"phone"),subject="s",text="hello")["thread"]
        self.accept(phone)
        self.assertEqual(desk.call("thread_status",thread=key)["delivery"],"delivered")
        self.stop(service)
        self.assertEqual(phone.read()["state"],"disconnected")
        self.assertEqual(desk.read()["state"],"disconnected")
        self.assertEqual(phone.call("peers")["items"],[])
        self.launch("")
        self.assertEqual(phone.read()["state"],"closed")
        self.assertIn("error",phone.call("thread_control",thread=key,action="resume"))
        self.machine("phone")
        self.assertEqual(phone.call("thread_status",thread=key)["state"],"closed")

    def test_settings_read_failure_preserves_resume(self):
        self.recover_settings(False)

    def test_missing_active_hub_settings_preserves_resume(self):
        self.launch()
        desk=self.screen("desk")
        self.join("phone")
        phone=self.screen("phone")
        dest=self.find(desk,"phone")
        source=self.find(phone,"desk")
        proposal=desk.call("send_message",to=dest,subject="s",text="first")
        key=proposal["thread"]
        self.accept(phone)
        self.assertEqual(desk.call("thread_status",thread=key)["delivery"],"delivered")
        hub=self.machine("desk")/"hub.json"
        backup=hub.rename(hub.with_suffix(".saved"))
        try:
            self.expect_settings_disconnect(key,desk,phone)
            self.assertIn(" disconnected",self.run_cli("network","status"))
        finally:
            backup.rename(hub)
        self.resume_after_settings_recovery(desk,phone,source,dest,proposal)
        self.finish_recovered_thread(desk,phone,key)

    def expect_settings_disconnect(self,key,*screens):
        for screen in screens:
            notice=screen.read()
            self.assertEqual(notice.get("event"),"notice",notice)
            self.assertEqual(notice.get("thread"),key,notice)
            self.assertEqual(notice.get("state"),"disconnected",notice)
            self.assertEqual(screen.call("peers")["items"],[])

    def expect_recovery_state(self,desk,phone,proposal,state):
        for screen in (desk,phone):
            status=screen.call("thread_status",thread=proposal["thread"])
            self.assertNotIn("event",status)
            self.assertEqual(status.get("thread"),proposal["thread"],status)
            self.assertEqual(status.get("state"),state,status)
            self.assertEqual(status.get("message"),proposal["message"],status)

    def resume_after_settings_recovery(self,desk,phone,source,dest,proposal):
        key=proposal["thread"]
        self.assertEqual(self.find(desk,"phone"),dest)
        self.assertEqual(self.find(phone,"desk"),source)
        self.expect_recovery_state(desk,phone,proposal,"disconnected")

        desk.write(method="thread_control",params={"thread":key,"action":"resume"})
        check=phone.read()
        self.assertEqual(check.get("event"),"verify",check)
        self.assertIs(check.get("resume"),True,check)
        self.assertEqual(check.get("to"),phone.id,check)
        self.assertTrue(check.get("challenge"),check)
        phone.write(method="verified",params={"challenge":check["challenge"],"active":True})
        control=phone.read()
        self.assertEqual(control.get("event"),"resume",control)
        self.assertEqual(control.get("thread"),key,control)
        self.assertEqual(control.get("to"),phone.id,control)
        self.assertEqual(control.get("to_message"),proposal["message"],control)
        self.assertTrue(control.get("control"),control)
        phone.write(method="continued",params={"thread":key,"control":control["control"],"status":"delivered"})
        result=desk.read()
        self.assertNotIn("event",result)
        self.assertEqual(result.get("thread"),key,result)
        self.assertEqual(result.get("state"),"open",result)
        self.expect_recovery_state(desk,phone,proposal,"open")

    def finish_recovered_thread(self,desk,phone,key):
        # Finish both archives before teardown removes the isolated accounts.
        self.assertEqual(desk.call("thread_control",thread=key,action="close")["state"],"closed")
        self.assertEqual(phone.read()["state"],"closed")

    def test_damaged_registration_preserves_resume(self):
        self.recover_settings(True)

    def recover_settings(self,damaged):
        self.launch()
        desk=self.screen("desk")
        node=self.join("phone")/"node.json"
        phone=self.screen("phone")
        dest=self.find(desk,"phone")
        source=self.find(phone,"desk")
        proposal=desk.call("send_message",to=dest,subject="s",text="first")
        key=proposal["thread"]
        self.accept(phone)
        hub=self.machine("desk")/"hub.json"
        cases=[(node,None,None),(hub,None,None)]
        if damaged:
            cases=[(hub,"auth",""),(hub,"id","short"),(node,"auth","short"),(node,"id","")]
        for path,field,value in cases:
            self.assertEqual(desk.call("thread_status",thread=key)["delivery"],"delivered")
            saved=path.read_bytes()
            if field:
                config=json.loads(saved)
                entry=config["members"]["phone"] if path==hub else config
                entry[field]=value
                path.write_text(json.dumps(config))
            else:
                path.write_bytes(b"{")
            try:
                self.expect_settings_disconnect(key,phone,desk)
                self.machine("phone")
                self.assertIn(" disconnected",self.run_cli("network","status"))
            finally:
                path.write_bytes(saved)
            self.resume_after_settings_recovery(desk,phone,source,dest,proposal)
        self.finish_recovered_thread(desk,phone,key)

    def test_offline_leave(self):
        service = self.launch()
        path = self.join("phone")
        self.stop(service)
        self.assertNotIn(" connected", self.run_cli("network","status"))
        self.run_cli("network","leave")
        self.assertFalse((path / "node.json").exists())

    def test_leave_disconnects_blocked_relay_before_returning(self):
        desk,phone,_=self.reply_loss_pair("thread_status",forward_reply=True)
        remote=self.find(phone,"desk")
        msg=phone.call("send_message",to=remote,subject="s",text="first")
        self.accept(desk)
        self.machine("phone")
        local=self.screen("local")
        phone.write(method="thread_status",params={"thread":msg["thread"]})
        self.assertTrue(self.dropped.wait(5))
        self.run_cli("network","leave")
        self.assertEqual([p["id"] for p in local.call("peers")["items"]],[phone.id])
        self.assertIn("error",local.call("send_message",to=remote,subject="s",text="after leave"))
        self.assertIn("error",phone.read())
        self.assertEqual(phone.read()["state"],"closed")
        self.release.set()
        self.assertEqual(desk.read()["state"],"closed")
        self.assertEqual(desk.call("peers")["items"],[])
        self.assertEqual([p["id"] for p in local.call("peers")["items"]],[phone.id])

    def test_leave_interrupts_continuous_partial_response(self):
        desk,phone,_=self.reply_loss_pair("thread_status",fragment=True)
        msg=phone.call("send_message",to=self.find(phone,"desk"),subject="s",text="first")
        self.accept(desk)
        self.machine("phone")
        phone.write(method="thread_status",params={"thread":msg["thread"]})
        self.assertTrue(self.dropped.wait(5))
        self.run_cli("network","leave")
        self.assertTrue(self.leave_received.wait(5))
        self.assertFalse(self.frame_complete.is_set())
        self.assertIn("error",phone.read())
        self.assertEqual(phone.read()["state"],"closed")

    def test_leave_interrupts_slow_upload(self):
        self.slow_upload(True)

    def test_slow_upload_without_leave_finishes(self):
        self.slow_upload(False)

    def slow_upload(self,leave):
        desk,phone,_=self.reply_loss_pair("upload",slow_upload=True)
        self.machine("phone")
        large=self.channel()
        params=self.signed("large",proof="large")
        params["title"]="x"*(5<<20)
        key=large.call("join",**params)["id"]
        self.assertTrue(self.dropped.wait(5))
        if leave:
            self.assertTrue(self.upload_progress.wait(5))
            self.run_cli("network","leave")
            self.release.set()
        self.assertTrue(self.upload_finished.wait(5))
        self.assertEqual(self.frame_complete.is_set(),not leave)
        if leave:
            self.assertEqual([p["id"] for p in large.call("peers")["items"]],[phone.id])
            self.assertFalse(any(p["id"].endswith(key) for p in desk.call("peers")["items"]))
        else:
            for _ in range(100):
                items=desk.call("peers")["items"]
                if any(p["id"].endswith(key) for p in items):
                    break
                time.sleep(0.02)
            self.assertEqual(len(items),2)
            self.assertTrue(any(p["title"]==params["title"] for p in items))

    def relay_pair(self):
        self.launch()
        desk = self.screen("desk")
        path = self.join("phone") / "node.json"
        self.proxy = socket.socket()
        self.addCleanup(self.proxy.close)
        self.proxy.bind(("127.0.0.1",0))
        self.proxy.listen()
        config = json.loads(path.read_text())
        config["address"] = f"127.0.0.1:{self.proxy.getsockname()[1]}"
        path.write_text(json.dumps(config))
        phone = self.screen("phone")
        self.machine("desk")
        self.link()
        return desk, phone, self.find(desk,"phone")

    def link(self):
        source,_ = self.proxy.accept()
        target = socket.create_connection(("127.0.0.1",int(self.address.split(":")[1])))
        self.hold = threading.Event()

        def forward():
            with source, target:
                try:
                    while True:
                        for s in select.select([source, target],[],[])[0]:
                            data = s.recv(65536)
                            if not data:
                                return
                            if s is source and self.hold.is_set():
                                continue
                            (target if s is source else source).sendall(data)
                except OSError:
                    return

        worker = threading.Thread(target=forward,daemon=True)
        worker.start()

        def cut():
            if worker.is_alive():
                try:
                    source.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass
                worker.join()

        self.cut = cut
        self.addCleanup(cut)

    def test_disconnect_before_handoff(self):
        desk, phone, dest = self.relay_pair()
        desk.call("send_message",to=dest,subject="s",text="body")
        self.assertEqual(phone.read()["event"],"offer")
        self.cut()
        self.assertEqual(desk.read()["delivery"],"undelivered")

    def test_sender_recovers_confirmed_non_delivery_before_handoff(self):
        self.recover_non_delivery("none")

    def test_close_during_recovery_notifies_confirmed_non_delivery(self):
        self.recover_non_delivery("during")

    def test_close_before_recovery_notifies_confirmed_non_delivery(self):
        self.recover_non_delivery("before")

    def recover_non_delivery(self,close):
        desk,phone,_ = self.relay_pair()
        msg = phone.call("send_message",to=self.find(phone,"desk"),subject="s",text="body")
        self.assertEqual(desk.read()["event"],"offer")
        self.cut()
        self.assertEqual(desk.read()["delivery"],"undelivered")
        initial=phone.read()
        self.assertEqual(initial["thread"],msg["thread"])
        self.assertEqual(initial["delivery"],"unknown")
        if close=="during":
            self.drop_reply(pause_recovery=True)
            self.assertTrue(self.dropped.wait(5))
        if close!="none":
            self.assertEqual(phone.call("thread_control",thread=msg["thread"],action="close")["state"],"closed")
        if close=="during":
            self.release.set()
        else:
            self.link()
        self.find(desk,"phone")
        notice=phone.read()
        self.assertEqual(notice.get("event"),"notice")
        self.assertEqual(notice["message"],msg["message"])
        self.assertEqual(notice["delivery"],"undelivered")
        self.assertEqual(notice["state"],"closed")
        status = phone.call("thread_status",thread=msg["thread"])
        self.assertEqual(status["delivery"],"undelivered")
        self.assertEqual(status["state"],"closed")


    def test_disconnect_during_handoff(self):
        desk, phone, dest = self.relay_pair()
        msg = desk.call("send_message",to=dest,subject="s",text="body")
        offer = phone.read()
        self.assertEqual(phone.call("ready",message=offer["message"])["event"],"deliver")
        self.cut()
        self.assertEqual(desk.read()["delivery"],"unknown")
        self.assertEqual(phone.read()["delivery"],"unknown")
        self.link()
        self.assertEqual(dest,self.find(desk,"phone"))
        self.assertEqual(phone.call("thread_status",thread=msg["thread"])["state"],"closed")
        self.assertIn("error",desk.call("thread_control",thread=msg["thread"],action="resume"))

    def test_waiting_resume_and_offline_close_before_republication(self):
        desk, phone, dest = self.relay_pair()
        msg = desk.call("send_message",to=dest,subject="s",text="body")
        key = msg["thread"]
        self.accept(phone)
        phone.call("reply",thread=key,to_message=msg["message"],kind="waiting",text="decision")
        self.accept(desk)
        self.assertEqual(phone.call("thread_status",thread=key)["state"],"waiting")
        self.cut()
        for screen in (desk,phone):
            self.assertEqual(screen.read()["state"],"disconnected")
            self.assertEqual(screen.call("peers")["items"],[])
        self.link()
        self.assertEqual(dest,self.find(desk,"phone"))
        self.assertIn("error",phone.call("reply",thread=key,to_message=msg["message"],kind="answer",text="too soon"))
        self.assertEqual(desk.resume(key,phone)["state"],"waiting")
        self.assertTrue(phone.notification["waiting"])
        self.assertEqual(phone.notification["to_message"],msg["message"])
        self.cut()
        for screen in (desk,phone):
            self.assertEqual(screen.read()["state"],"disconnected")
        self.assertEqual(phone.call("thread_control",thread=key,action="close")["state"],"closed")
        self.link()
        self.assertEqual(desk.read()["state"],"closed")
        self.assertEqual(dest,self.find(desk,"phone"))
        self.assertIn("error",desk.call("thread_control",thread=key,action="resume"))

    def test_last_idle_exit_waits_for_delayed_snapshot(self):
        desk,phone,dest=self.reply_loss_pair("thread_status",forward_reply=True)
        key=desk.call("send_message",to=dest,subject="s",text="first")["thread"]
        self.accept(phone)
        self.assertEqual(desk.call("thread_status",thread=key)["delivery"],"delivered")
        phone.write(method="thread_status",params={"thread":key})
        self.assertTrue(self.dropped.wait(5))
        phone.proc.stdin.close()
        self.wait_for_exit(phone.proc)
        self.assertFalse(self.departure_processed.wait(0.7))
        self.release.set()
        self.assertEqual(desk.read()["state"],"closed")
        self.assertTrue(self.departure_processed.wait(5))

    def test_last_relay_exit_ends_thread_without_waiting_for_reconnect(self):
        desk, phone, dest = self.relay_pair()
        key = desk.call("send_message",to=dest,subject="s",text="body")["thread"]
        self.accept(phone)
        phone.proc.stdin.close()
        self.wait_for_exit(phone.proc)
        notice = desk.read()
        self.assertEqual(notice["state"],"closed")
        self.assertIn("error",desk.call("thread_control",thread=key,action="resume"))

    def test_resume_checks_each_open_view(self):
        desk,phone,dest = self.relay_pair()
        key = desk.call("send_message",to=dest,subject="s",text="body")["thread"]
        self.accept(phone)
        self.machine("phone")
        other = self.screen("phone")
        self.assertEqual(other.id, phone.id)
        self.machine("desk")
        self.cut()
        self.assertEqual(desk.read()["state"], "disconnected")
        for view in (phone,other):
            self.assertEqual(view.read()["state"], "disconnected")
        self.link()
        self.assertEqual(dest, self.find(desk,"phone"))
        desk.write(method="thread_control",params={"thread":key,"action":"resume"})
        first, second = phone.read(), other.read()
        phone.write(method="verified",params={"challenge":first["challenge"],"active":False})
        self.assertIn("items",phone.call("peers"))
        other.write(method="verified",params={"challenge":second["challenge"],"active":True})
        control = other.read()
        self.assertEqual(control["event"],"resume")
        other.write(method="continued",params={"thread":key,"control":control["control"],"status":"delivered"})
        self.assertEqual(desk.read()["state"],"open")

    def test_dsh_rejoin_tracks_remote_discussion_and_requires_manual_resume(self):
        self.launch()
        desk=self.screen("desk")
        self.join("phone")
        self.channel("dsh")
        view=self.channel("dsh")
        params=self.signed("web",proof="tab",product="dsh")
        first=view.call("join",**params)
        msg=desk.call("send_message",to=self.find(desk,"phone"),subject="s",text="first")
        self.accept(view)
        view.proc.stdin.close()
        self.wait_for_exit(view.proc)
        self.assertEqual(desk.read()["state"],"disconnected")
        again=self.channel("dsh")
        joined=again.call("join",**params)
        self.assertEqual(joined["id"],first["id"])
        key=msg["thread"]
        self.assertIn(key,joined["threads"])
        self.assertIn(key,joined["disconnected"])
        self.find(desk,"phone")
        self.assertIn("error",again.call("reply",thread=key,to_message=msg["message"],kind="answer",text="early"))
        desk.write(method="thread_control",params={"thread":key,"action":"resume"})
        control=again.read()
        self.assertEqual(control["event"],"resume")
        again.write(method="continued",params={"thread":key,"control":control["control"],"status":"delivered"})
        self.assertEqual(desk.read()["state"],"open")

    def test_local_turn_and_limit_resume_with_identical_paths(self):
        self.launch()
        a = self.screen("same")
        self.join("phone")
        b = self.screen("same")
        dest = self.find(a,"phone")
        start = a.call("send_message",to=dest,subject="s",text="first")
        key = start["thread"]
        msg = self.accept(b)
        self.assertEqual(b.call("thread_status",thread=key)["next"],b.id)
        for _ in range(8):
            result = b.call("reply",thread=key,to_message=msg["message"],kind="answer",text="next")
            self.assertEqual(result["status"],"accepted")
            msg = self.accept(a)
            a,b = b,a
        self.assertEqual(a.read()["state"],"paused")
        self.assertEqual(b.read()["state"],"paused")
        self.assertEqual(a.resume(key,b)["state"],"open")
        self.assertEqual(b.call("reply",thread=key,to_message=msg["message"],kind="conclusion",
                                text="done")["status"],"accepted")
        self.accept(a)
        for screen in (a,b):
            self.assertEqual(screen.read()["state"],"closed")
        self.run_cli("prune","--cwd",str(self.work),"--apply")
        self.assertFalse(b.call("thread_status",thread=key)["recorded"])
        self.assertTrue(a.call("thread_status",thread=key)["recorded"])

    def test_archive_failure_is_local(self):
        self.launch()
        a = self.screen("desk")
        self.join("phone")
        self.env["XDG_DATA_HOME"] = str(self.root / "blocked")
        (self.root / "blocked").write_text("unavailable")
        b = self.screen("phone")
        key = a.call("send_message",to=self.find(a,"phone"),subject="s",text="body")["thread"]
        self.assertFalse(self.accept(b)["recorded"])
        self.assertFalse(b.call("thread_status",thread=key)["recorded"])
        self.assertTrue(a.call("thread_status",thread=key)["recorded"])

    def test_rejected_offer_does_not_relabel_previous_message(self):
        self.launch()
        a = self.screen("desk")
        self.join("phone")
        b = self.screen("phone")
        msg = a.call("send_message",to=self.find(a,"phone"),subject="topic",text="delivered-body")
        self.accept(b)
        key = msg["thread"]
        b.call("reply",thread=key,to_message=msg["message"],kind="answer",text="rejected-body")
        event = a.read()
        self.assertEqual(event["event"],"offer")
        a.write(method="reject",params={"message":event["message"]})
        event = a.read()
        self.assertEqual(event["delivery"],"undelivered")
        self.machine("desk")
        archive = a.call("thread_status",thread=key)["activity_id"]
        output = self.run_cli("show",archive)
        self.assertNotIn("rejected-body",output)
        rpc = self.connect()
        items = rpc("activity",cwd=str(self.work),id=archive)["items"]
        self.assertEqual([(item["text"],item["status"]) for item in items],[("delivered-body","delivered")])

    def test_lost_receipt_preserves_local_product_evidence(self):
        desk,phone,dest = self.relay_pair()
        msg = desk.call("send_message",to=dest,subject="s",text="body")
        offer = phone.read()
        self.assertEqual(phone.call("ready",message=offer["message"])["event"],"deliver")
        self.hold.set()
        phone.write(method="delivered",params={"message":msg["message"]})
        self.assertIn("items",phone.call("peers"))
        self.cut()
        self.assertEqual(desk.read()["delivery"],"unknown")
        self.assertEqual(phone.read()["delivery"],"delivered")

    def test_settings_write_failure_requires_new_invitation(self):
        self.launch()
        invitation = self.invite("phone")
        directory = self.machine("phone")
        directory.mkdir(mode=0o700,parents=True)
        sandbox = self.sandbox[:-1]+["--ro-bind",str(directory),str(directory),"--"]
        p = subprocess.run(sandbox+self.cli+["network","join"],cwd=self.work,env=self.env,
                           capture_output=True,text=True,input=invitation+"yes\n")
        self.assertNotEqual(p.returncode,0)
        self.assertIn("hub revoke phone",p.stderr)
        self.assertNotIn(" connected",self.run_cli("network","status"))
        self.command("network","join",data=invitation+"yes\n",success=False)
        self.machine("desk")
        self.run_cli("hub","revoke","phone")
        self.join("phone")

    def drop_reply(self, method=None, *, pause_recovery=False, pause_close=False, forward_reply=False, fragment=False, drop_request=False, slow_upload=False):
        """Use the isolated Hub's own TLS identity and forward real requests to it."""
        c = json.loads((self.machine("desk")/"hub.json").read_text())
        client = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        client.load_verify_locations(cadata=c["cert"])
        server = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        identity = self.root / "test-hub.pem"
        with open(os.open(identity, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "w") as f:
            f.write(c["key"]+c["cert"])
        server.load_cert_chain(identity)
        identity.unlink()
        if not pause_recovery:
            self.proxy = socket.socket()
            self.addCleanup(self.proxy.close)
            self.proxy.bind(("127.0.0.1",0))
            self.proxy.listen()
        self.dropped = threading.Event()
        self.frame_complete=threading.Event()
        self.upload_finished=threading.Event()
        self.upload_progress=threading.Event()
        self.leave_received=threading.Event()
        self.release = threading.Event()
        self.departure_processed = threading.Event()
        self.addCleanup(self.release.set)
        if pause_close:
            self.closing=threading.Event()
            self.finish_close=threading.Event()
            self.addCleanup(self.finish_close.set)

        def frame(sock):
            def read(size):
                data = bytearray()
                while len(data)<size:
                    chunk = sock.recv(size-len(data))
                    if not chunk:
                        raise EOFError
                    data.extend(chunk)
                return data
            header=read(4)
            return header+read(int.from_bytes(header,"big"))

        def relay():
            raw,_=self.proxy.accept()
            if slow_upload:
                raw.setsockopt(socket.SOL_SOCKET,socket.SO_RCVBUF,65536)
            with server.wrap_socket(raw,server_side=True) as node:
                upstream=socket.create_connection(("127.0.0.1",int(self.address.split(":")[1])))
                with client.wrap_socket(upstream,server_hostname="agentic-connector") as hub:
                    sent_departure=False
                    while True:
                        if slow_upload and not self.upload_finished.is_set():
                            header=node.recv(4)
                            if not header:
                                return
                            size=int.from_bytes(header,"big")
                            hub.sendall(header)
                            large=size>1<<20
                            if large:
                                self.dropped.set()
                                self.release.wait(0.35)
                            try:
                                while size:
                                    if large:
                                        self.release.wait(0.005)
                                    chunk=node.recv(min(16384,size))
                                    if not chunk:
                                        return
                                    hub.sendall(chunk)
                                    size-=len(chunk)
                                    if large:
                                        self.upload_progress.set()
                                if large:
                                    self.frame_complete.set()
                            finally:
                                if large:
                                    self.upload_finished.set()
                            node.sendall(frame(hub))
                            continue
                        request=frame(node)
                        if fragment and json.loads(request[4:]).get("leave"):
                            self.leave_received.set()
                        # The sender requests the next batch only after persisting
                        # the events from the previous response.
                        if sent_departure:
                            self.departure_processed.set()
                        if drop_request and any(cmd["request"]["method"]==method for cmd in json.loads(request[4:]).get("commands",[])):
                            return
                        hub.sendall(request)
                        reply=frame(hub)
                        if pause_recovery:
                            if json.loads(request[4:]).get("recover"):
                                self.dropped.set()
                                self.release.wait(10)
                            elif pause_close and json.loads(request[4:]).get("closed"):
                                self.closing.set()
                                self.finish_close.wait(10)
                        elif method is None or any(cmd["request"]["method"]==method
                                                 for cmd in json.loads(request[4:]).get("commands",[])):
                            if fragment:
                                node.sendall(reply[:5])
                                self.dropped.set()
                                step=max(1,len(reply)//100)
                                for offset in range(5,len(reply),step):
                                    if select.select([node],[],[],0.02)[0]:
                                        break
                                    if offset+step>=len(reply):
                                        self.frame_complete.set()
                                    node.sendall(reply[offset:offset+step])
                                continue
                            self.dropped.set()
                            self.release.wait(10)
                            if not forward_reply:
                                return
                        node.sendall(reply)
                        sent_departure=self.dropped.is_set() and json.loads(request[4:]).get("peers")==[]
        def forward():
            try:
                relay()
            except (EOFError,OSError):
                return
        threading.Thread(target=forward,daemon=True).start()
        return f"127.0.0.1:{self.proxy.getsockname()[1]}"

    def test_unread_registration_response_is_not_retried(self):
        self.launch()
        invitation = self.invite("phone")
        invite = json.loads(base64.b64decode(invitation))
        invite["address"]=self.drop_reply()
        self.release.set()
        redirected=base64.b64encode(json.dumps(invite).encode()).decode()
        path=self.machine("phone")
        result = self.command("network","join",data=redirected+"\nyes\n",success=False)
        self.assertTrue(self.dropped.is_set())
        self.assertIn("hub revoke phone",result)
        self.assertFalse((path/"node.json").exists())
        self.assertNotIn(" connected",self.run_cli("network","status"))
        self.machine("other")
        self.command("network","join",data=invitation+"yes\n",success=False)
        self.machine("desk")
        self.run_cli("hub","revoke","phone")
        self.join("phone")

    def reply_loss_pair(self, method, *, forward_reply=False, fragment=False, drop_request=False, slow_upload=False):
        self.launch()
        desk=self.screen("desk")
        path=self.join("phone")/"node.json"
        node=json.loads(path.read_text())
        node["address"]=self.drop_reply(method,forward_reply=forward_reply,fragment=fragment,drop_request=drop_request,slow_upload=slow_upload)
        path.write_text(json.dumps(node))
        self.machine("phone")
        phone=self.screen("phone")
        self.machine("desk")
        return desk,phone,self.find(desk,"phone")

    def surviving_caller(self,forward_reply):
        desk,phone,_=self.reply_loss_pair("send_message",forward_reply=forward_reply)
        self.machine("phone")
        caller=self.channel()
        caller.write(method="join",params=self.signed("phone"))
        challenge=phone.read()
        phone.write(method="verified",params={"challenge":challenge["challenge"],"active":True})
        self.assertEqual(caller.read()["id"],phone.id)
        caller.write(method="send_message",params={"to":self.find(caller,"desk"),
                                                  "subject":"s","text":"sent"})
        self.assertTrue(self.dropped.wait(5))
        accepted=self.accept(desk)
        other=self.screen("phone")
        self.assertEqual(other.id,phone.id)
        phone.proc.stdin.close()
        self.wait_for_exit(phone.proc)
        self.release.set()
        result=caller.read()
        for field in ("thread","message"):
            self.assertEqual(result.get(field),accepted[field])
        if forward_reply:
            self.assertEqual(result["status"],"accepted")
        else:
            self.assertEqual(result["delivery"],"unknown")

    def test_caller_survives_selected_screen_departure(self):
        self.surviving_caller(True)

    def test_caller_identifies_lost_response_after_screen_departure(self):
        self.surviving_caller(False)

    def last_client_during_acceptance(self,method,*,recover=False,delivery="delivered"):
        desk,phone,dest=self.reply_loss_pair(method,forward_reply=not recover)
        expected=[]
        if method=="reply":
            msg=desk.call("send_message",to=dest,subject="s",text="first")
            self.accept(phone)
            expected.append(("first","delivered"))
            phone.write(method="reply",params={"thread":msg["thread"],"kind":"answer",
                                               "to_message":msg["message"],"text":"last"})
        else:
            phone.write(method="send_message",params={"to":self.find(phone,"desk"),
                                                      "subject":"s","text":"last"})
        self.assertTrue(self.dropped.wait(5))
        if delivery=="delivered":
            data=self.accept(desk)
        else:
            offer=desk.read()
            data=desk.call("ready",message=offer["message"])
        expected.append((data["text"],delivery))
        if recover:
            self.release.set()
            self.assertEqual(desk.read()["delivery"],delivery)
            self.assertEqual(phone.read()["message"],data["message"])
            if method=="reply":
                self.assertEqual(phone.read()["state"],"disconnected")
            self.drop_reply(pause_recovery=True)
            self.assertTrue(self.dropped.wait(5))
        phone.proc.stdin.close()
        self.wait_for_exit(phone.proc)
        self.release.set()
        if delivery=="delivered":
            self.assertEqual(desk.read()["state"],"closed")
        self.assertTrue(self.departure_processed.wait(5))
        self.machine("phone")
        rpc=self.connect()
        archives=rpc("activities",cwd=str(self.work))["items"]
        self.assertEqual(len(archives),1)
        self.assertEqual(archives[0]["status"],"closed")
        items=rpc("activity",cwd=str(self.work),id=archives[0]["id"])["items"]
        self.assertEqual([(i["text"],i["status"]) for i in items],expected)
        if recover:
            self.run_cli("prune","--id",archives[0]["id"],"--apply")
            self.assertEqual(rpc("activities",cwd=str(self.work))["items"],[])

    def test_last_client_exits_during_proposal_acceptance(self):
        self.last_client_during_acceptance("send_message")

    def test_last_client_exits_during_reply_acceptance(self):
        self.last_client_during_acceptance("reply")

    def test_last_client_exits_during_proposal_recovery(self):
        self.last_client_during_acceptance("send_message",recover=True)

    def test_last_client_exits_during_reply_recovery(self):
        self.last_client_during_acceptance("reply",recover=True)

    def test_last_client_exits_during_terminal_reply_recovery(self):
        self.last_client_during_acceptance("reply",recover=True,delivery="unknown")

    def test_resume_when_only_the_receipt_response_was_lost(self):
        desk,phone,dest=self.reply_loss_pair("delivered")
        msg=desk.call("send_message",to=dest,subject="s",text="body")
        offer=phone.read()
        self.assertEqual(phone.call("ready",message=offer["message"])["event"],"deliver")
        phone.write(method="delivered",params={"message":msg["message"]})
        self.assertTrue(self.dropped.wait(5))
        self.assertEqual(desk.call("thread_status",thread=msg["thread"])["delivery"],"delivered")
        self.release.set()
        self.assertEqual(desk.read()["state"],"disconnected")
        self.assertEqual(phone.read()["delivery"],"delivered")
        self.link()
        self.assertEqual(dest,self.find(desk,"phone"))
        self.assertEqual(desk.resume(msg["thread"],phone)["state"],"open")

    def sender_missing_confirmation(self):
        desk,phone,_=self.reply_loss_pair("thread_status")
        msg=phone.call("send_message",to=self.find(phone,"desk"),subject="s",text="body")
        phone.write(method="thread_status",params={"thread":msg["thread"]})
        self.assertTrue(self.dropped.wait(5))
        self.accept(desk)
        self.release.set()
        self.assertEqual(desk.read()["state"],"disconnected")
        self.assertIn("error",phone.read())
        self.assertEqual(phone.read()["delivery"],"unknown")
        return desk,phone,msg

    def test_local_close_during_recovery_precedes_remote_resume(self):
        desk,phone,msg=self.sender_missing_confirmation()
        key=msg["thread"]
        self.drop_reply(pause_recovery=True)
        self.assertTrue(self.dropped.wait(5))
        self.assertEqual(phone.call("thread_control",thread=key,action="close")["state"],"closed")
        self.assertIn("error",desk.call("thread_control",thread=key,action="resume"))
        self.release.set()
        self.assertEqual(desk.read()["state"],"closed")
        self.find(desk,"phone")
        self.assertIn("error",desk.call("thread_control",thread=key,action="resume"))

    def test_sender_recovers_delivery_confirmed_after_its_last_update(self):
        desk,phone,msg=self.sender_missing_confirmation()
        self.link()
        self.find(desk,"phone")
        notice=phone.read()
        self.assertEqual(notice.get("event"),"notice")
        self.assertEqual(notice["message"],msg["message"])
        self.assertEqual(notice["delivery"],"delivered")
        self.assertEqual(notice["state"],"disconnected")
        self.assertIn("resume",notice["instruction"])
        self.find(phone,"desk")
        state=phone.call("thread_status",thread=msg["thread"])
        self.assertEqual(state["delivery"],"delivered")
        self.assertEqual(state["state"],"disconnected")
        self.machine("phone")
        activity=self.connect()("activity",cwd=str(self.work),id=state["activity_id"])
        self.assertEqual(activity["items"][0]["status"],"delivered")
        self.assertEqual(phone.resume(msg["thread"],desk)["state"],"open")

    def test_lost_refusal_preserves_the_original_turn_and_archive(self):
        desk,phone,_=self.reply_loss_pair("reply")
        msg=phone.call("send_message",to=self.find(phone,"desk"),subject="s",text="first")
        self.accept(desk)
        key=msg["thread"]
        archive=phone.call("thread_status",thread=key)["activity_id"]
        phone.write(method="reply",params={"thread":key,"kind":"answer",
                                          "to_message":msg["message"],"text":"out of turn"})
        self.assertTrue(self.dropped.wait(5))
        self.release.set()
        self.assertEqual(desk.read()["state"],"disconnected")
        phone.read()
        self.machine("phone")
        activity=self.connect()
        def check_archive():
            items=activity("activity",cwd=str(self.work),id=archive)["items"]
            self.assertEqual([(i["text"],i["status"]) for i in items],[("first","delivered")])
        check_archive()
        self.assertEqual(phone.read()["state"],"disconnected")
        self.machine("desk")
        self.link()
        self.find(phone,"desk")
        state=phone.call("thread_status",thread=key)
        self.assertEqual(state["message"],msg["message"])
        self.assertEqual(state["state"],"disconnected")
        check_archive()
        self.assertEqual(phone.resume(key,desk)["state"],"open")

    def lost_acceptance(self, method):
        desk,phone,dest=self.reply_loss_pair(method)
        if method=="reply":
            original=desk.call("send_message",to=dest,subject="discussion",text="initial")
            self.accept(phone)
            phone.write(method="reply",params={"thread":original["thread"],"kind":"answer",
                                              "to_message":original["message"],"text":"lost-response"})
        else:
            phone.write(method="send_message",params={"to":self.find(phone,"desk"),
                                                      "subject":"discussion","text":"lost-response"})
        self.assertTrue(self.dropped.wait(5))
        offer=desk.read()
        data=desk.call("ready",message=offer["message"])
        self.assertEqual(data["text"],"lost-response")
        self.release.set()
        result=phone.read()
        self.assertEqual(result.get("delivery"),"unknown")
        for field in ("thread","message"):
            self.assertEqual(result[field],data[field])
        self.assertEqual(desk.read()["delivery"],"unknown")
        self.assertFalse(result["recorded"])
        if method=="reply":
            self.assertEqual(phone.read()["state"],"disconnected")
        self.link()
        self.assertEqual(dest,self.find(desk,"phone"))
        notice=phone.read()
        self.assertEqual(notice["event"],"notice")
        self.assertEqual(notice["message"],data["message"])
        self.assertEqual(notice["state"],"closed")
        self.find(phone,"desk")
        status=phone.call("thread_status",thread=data["thread"])
        self.assertEqual(status["message"],data["message"])
        self.assertEqual(status["delivery"],"unknown")
        self.machine("phone")
        items=self.connect()("activity",cwd=str(self.work),id=status["activity_id"])["items"]
        self.assertEqual(items[-1]["status"],"unknown")
        self.assertEqual(items[-1]["text"],"lost-response")
        if method=="reply":
            self.assertEqual(items[0]["status"],"delivered")
        self.machine("desk")
        self.assertEqual(desk.call("thread_status",thread=data["thread"])["state"],"closed")

    def test_proposal_without_hub_ack_keeps_identity_and_archive(self):
        self.lost_acceptance("send_message")

    def test_lost_initial_proposal_notifies_all_views_without_archive(self):
        desk,phone,dest=self.reply_loss_pair("send_message",drop_request=True)
        self.machine("phone")
        other=self.screen("phone")
        self.assertEqual(phone.id,other.id)
        result=phone.call("send_message",to=self.find(phone,"desk"),subject="s",text="never reached Hub")
        self.assertEqual(result["delivery"],"unknown")
        self.machine("desk")
        self.link()
        self.assertEqual(dest,self.find(desk,"phone"))
        for screen in (phone,other):
            screen.write(method="peers",params={})
            notice=screen.read()
            self.assertEqual(notice.get("event"),"notice")
            for field in ("thread","message"):
                self.assertEqual(notice[field],result[field])
            self.assertEqual(notice["state"],"closed")
            self.assertEqual(notice["delivery"],"unknown")
            self.assertFalse(notice["recorded"])
            self.assertIsNone(notice["activity_id"])
            self.assertIn("items",screen.read())
        self.machine("phone")
        self.assertEqual(self.connect()("activities",cwd=str(self.work))["items"],[])

    def test_lost_acceptance_after_recipient_already_replied(self):
        desk,phone,dest=self.reply_loss_pair("send_message")
        phone.write(method="send_message",params={"to":self.find(phone,"desk"),
                                                  "subject":"discussion","text":"original"})
        self.assertTrue(self.dropped.wait(5))
        proposal=self.accept(desk)
        key=proposal["thread"]
        answer=desk.call("reply",thread=key,to_message=proposal["message"],kind="answer",text="unseen")
        self.assertEqual(answer["status"],"accepted")
        self.release.set()
        self.assertEqual(phone.read()["message"],proposal["message"])
        self.assertEqual(desk.read()["delivery"],"undelivered")
        self.link()
        self.assertEqual(dest,self.find(desk,"phone"))
        self.machine("phone")
        rpc=self.connect()
        archives=rpc("activities",cwd=str(self.work))["items"]
        self.assertEqual(len(archives),1)
        self.assertEqual(archives[0]["status"],"closed")
        items=rpc("activity",cwd=str(self.work),id=archives[0]["id"])["items"]
        self.assertEqual([(i["text"],i["status"]) for i in items],[("original","delivered")])
        notice=phone.read()
        self.assertEqual(notice["message"],proposal["message"])
        self.assertEqual(notice["delivery"],"delivered")

    def test_archived_proposal_settles_after_unseen_reply(self):
        desk,phone,dest=self.reply_loss_pair("thread_status")
        msg=phone.call("send_message",to=self.find(phone,"desk"),subject="s",text="original")
        self.assertTrue(msg["recorded"])
        key=msg["thread"]
        phone.write(method="thread_status",params={"thread":key})
        self.assertTrue(self.dropped.wait(5))
        self.accept(desk)
        answer=desk.call("reply",thread=key,to_message=msg["message"],kind="answer",text="unseen")
        self.assertEqual(answer["status"],"accepted")
        self.release.set()
        self.assertIn("error",phone.read())
        initial=phone.read()
        self.assertEqual(initial["message"],msg["message"])
        self.assertEqual(initial["delivery"],"unknown")
        self.assertEqual(desk.read()["delivery"],"undelivered")
        self.link()
        self.assertEqual(dest,self.find(desk,"phone"))
        self.machine("phone")
        rpc=self.connect()
        items=rpc("activity",cwd=str(self.work),id=initial["activity_id"])["items"]
        self.assertEqual([(i["text"],i["status"]) for i in items],[("original","delivered")])
        notice=phone.read()
        self.assertEqual(notice["message"],msg["message"])
        self.assertEqual(notice["delivery"],"delivered")
        self.assertEqual(notice["state"],"closed")
        self.assertEqual(notice["activity_id"],initial["activity_id"])

    def test_reply_without_hub_ack_keeps_identity_and_archive(self):
        self.lost_acceptance("reply")

    def test_close_unconfirmed_proposal_offline(self):
        desk,phone,dest=self.reply_loss_pair("send_message")
        phone.write(method="send_message",params={"to":self.find(phone,"desk"),
                                                  "subject":"discussion","text":"proposal"})
        self.assertTrue(self.dropped.wait(5))
        accepted=self.accept(desk)
        self.release.set()
        self.assertEqual(desk.read()["state"],"disconnected")
        result=phone.read()
        key=result["thread"]
        self.assertEqual(key,accepted["thread"])
        self.assertEqual(result["delivery"],"unknown")
        closed=phone.call("thread_control",thread=key,action="close")
        self.assertEqual(closed.get("state"),"closed")
        self.assertEqual(closed["message"],accepted["message"])
        self.assertEqual(phone.call("thread_status",thread=key)["state"],"closed")
        self.link()
        self.assertEqual(desk.read()["state"],"closed")
        self.assertEqual(dest,self.find(desk,"phone"))
        self.assertIn("error",desk.call("thread_control",thread=key,action="resume"))
        notice=phone.read()
        self.assertEqual((notice["state"],notice["delivery"]),("closed","delivered"))
        self.machine("phone")
        items=self.connect()("activity",cwd=str(self.work),id=notice["activity_id"])["items"]
        self.assertEqual([(i["text"],i["status"]) for i in items],[("proposal","delivered")])

    def close_during_reply_recovery(self,delivery):
        desk,phone,dest=self.reply_loss_pair("reply")
        msg=desk.call("send_message",to=dest,subject="s",text="first")
        key=msg["thread"]
        self.accept(phone)
        phone.write(method="reply",params={"thread":key,"kind":"answer",
                                          "to_message":msg["message"],"text":"second"})
        self.assertTrue(self.dropped.wait(5))
        offer=desk.read()
        data=desk.call("ready",message=offer["message"])
        if delivery=="delivered":
            self.assertEqual(desk.call("delivered",message=data["message"])["delivery"],delivery)
        self.release.set()
        self.assertEqual(desk.read()["delivery"],delivery)
        self.assertEqual(phone.read()["message"],data["message"])
        self.assertEqual(phone.read()["state"],"disconnected")
        self.drop_reply(pause_recovery=True,pause_close=True)
        self.assertTrue(self.dropped.wait(5))
        closed=phone.call("thread_control",thread=key,action="close")
        self.assertEqual(closed["state"],"closed")
        self.release.set()
        self.assertTrue(self.closing.wait(5))
        notice=phone.read()
        self.assertEqual(notice["event"],"notice")
        self.assertEqual(notice["message"],data["message"])
        self.assertEqual((notice["state"],notice["delivery"]),("closed",delivery))
        self.machine("phone")
        archive=closed["activity_id"]
        rpc=self.connect()
        items=rpc("activity",cwd=str(self.work),id=archive)["items"]
        self.assertEqual([(i["text"],i["status"]) for i in items],
                         [("first","delivered"),("second",delivery)])
        self.run_cli("prune","--id",archive,"--apply")
        self.assertIn("error",rpc("activity",cwd=str(self.work),id=archive))
        self.finish_close.set()
        if delivery=="delivered":
            self.assertEqual(desk.read()["state"],"closed")
        self.machine("desk")
        self.assertEqual(dest,self.find(desk,"phone"))
        self.assertIn("error",desk.call("thread_control",thread=key,action="resume"))
        status=phone.call("thread_status",thread=key)
        self.assertEqual((status["state"],status["delivery"]),("closed",delivery))
        self.assertFalse(status["recorded"])

    def test_close_during_delivered_reply_recovery(self):
        self.close_during_reply_recovery("delivered")

    def test_close_during_unknown_reply_recovery(self):
        self.close_during_reply_recovery("unknown")

    def test_already_open_conversation_and_later_screen_while_other_link_is_down(self):
        desk,phone,dest = self.relay_pair()
        self.machine("tablet")
        tablet = self.screen("first")
        self.assertEqual(tablet.call("peers")["items"],[])
        self.join("tablet")
        tablet_id = self.find(desk,"tablet")
        self.cut()
        other = self.screen("later")
        self.assertEqual(self.find(other,"desk"),self.find(tablet,"desk"))
        msg = desk.call("send_message",to=tablet_id,subject="s",text="for tablet")
        self.assertEqual(self.accept(tablet)["message"],msg["message"])
        self.assertIn("error",desk.call("send_message",to=dest,subject="s",text="stale"))
        self.assertEqual(self.find(tablet,"tablet"),other.id)
        self.assertEqual(phone.call("peers")["items"],[])
