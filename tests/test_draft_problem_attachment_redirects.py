"""Focused selections of the original test_draft_problem_attachment tests."""
from __future__ import annotations

import test_draft_problem_attachment as fixtures
from test_draft_problem_attachment import (
    RefusedRedirectError,
    SameOriginRedirectHandler,
    _EARLIER_DOI,
    _HostileBucketZenodoApi,
    _HostileDraftLinkZenodoApi,
    _JSON_HEADERS,
    _OPEN_URL_OF_THE_COMMAND,
    _PROBLEM_DEPOSIT,
    _PROBLEM_ID,
    _RecordingHandler,
    _answer_like_exactory,
    _build_uncertain_creation_advice,
    _draft,
    _read_journal,
    _run_draft_command,
    _serve_on_loopback,
    build_unconfirmed_write_msg,
    contextlib,
    get_origin,
    io,
    open_url_within_origin,
    os,
    socket,
    unittest,
    urllib,
)


class TestDirectCreationThatZenodoAppliedBeforeARedirect(fixtures.TestDirectCreationThatZenodoAppliedBeforeARedirect):
    def test_the_command_refuses_the_redirect_and_says_that_a_draft_may_exist(self) -> None:
        created_deposition_ids: list[int] = []

        def respond(method: str, path: str) -> tuple[int, dict, bytes]:
            if method == "POST" and path == "/api/deposit/depositions":
                # The stand-in creates the draft, and only then answers the creation request.
                created_deposition_ids.append(4242)
                return 303, {"Location": "/api/deposit/depositions/4242"}, b""
            return 404, _JSON_HEADERS, b'{"status": 404}'
        url, received = _serve_on_loopback(self, respond)
        _draft._open_url = _OPEN_URL_OF_THE_COMMAND

        with unittest.mock.patch.dict(_draft._ZENODO_API_URLS, {"sandbox": f"{url}/api"}):
            stdout_text, stderr_text = self._deposit_on_split_streams(["--publish", "--creator", "Shiroshita, Ryosuke"],
                                                                      expected_exit_code=1)

        self.assertTrue(stderr_text.endswith(
            "Zenodo answered the POST request with a redirect. The command does not follow a redirect of a POST request,"
            f" so the result of the request is not confirmed. {_build_uncertain_creation_advice(url)}\n"), stderr_text)
        self.assertEqual(stdout_text, "")
        self.assertEqual(received, [("POST", "/api/deposit/depositions", "Bearer sandbox-token")])
        self.assertEqual(created_deposition_ids, [4242])


class TestExactoryRedirects(fixtures.TestExactoryRedirects):
    def test_a_redirect_at_the_problem_check_of_a_deposit_for_a_problem_creates_nothing(self) -> None:
        url, received = self._serve_exactory(("GET", f"/api/v1/math-problems/{_PROBLEM_ID}"))

        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)

        self.assertIn(f"exactory problem {_PROBLEM_ID} failed, so nothing was deposited:", output)
        self.assertIn(self._build_read_refusal_msg(url), output)
        self.assertEqual(self.other_received, [])
        self.assertEqual(self.fake_api.requests, [])
        self.assertFalse((self.workspace_dir / ".exactory" / "problem-deposit.json").exists())

    def test_a_redirect_of_the_attachment_stops_attach_problem_and_the_record_stays_pending(self) -> None:
        papers_path = f"/api/v1/math-problems/{_PROBLEM_ID}/papers"
        for status in (301, 302, 303, 307, 308):
            with self.subTest(status=status):
                self.other_received.clear()
                url, received = self._serve_exactory(("POST", papers_path), status)
                journal = self._record_pending_journal(url)

                output = _run_draft_command(["attach-problem"], 1, self)

                self.assertIn(self._build_write_refusal_msg(url), output)
                # Attaching again changes nothing, so the draft command keeps its own advice to retry the attachment.
                self.assertIn("Resolve that cause. Then run exactory-draft attach-problem. It attaches the recorded record"
                              " and publishes nothing.", output)
                # The answer of the other origin would have looked like the answer to the write.
                self.assertEqual([(method, path) for method, path, _ in received],
                                 [("POST", papers_path)])
                self.assertEqual(self.other_received, [])
                self.assertEqual(_read_journal(self.workspace_dir), journal)

    def test_a_redirect_of_the_attachment_within_the_origin_stops_attach_problem_and_the_record_stays_pending(self) -> None:
        papers_path = f"/api/v1/math-problems/{_PROBLEM_ID}/papers"
        for status in (301, 302, 303, 307, 308):
            with self.subTest(status=status):
                # The target answers with success, so a followed redirect would look like a finished attachment.
                url, received = self._serve_exactory(("POST", papers_path), status, location="/api/v1/moved")
                journal = self._record_pending_journal(url)

                output = _run_draft_command(["attach-problem"], 1, self)

                self.assertIn(f"The exactory server at {url} answered the POST request with a redirect. The command"
                              f" does not follow a redirect of a POST request. {build_unconfirmed_write_msg(url)}",
                              output)
                self.assertIn(f"Record {_EARLIER_DOI} belongs to the earlier deposit for this problem. This run published nothing."
                              f" Attaching it to problem {_PROBLEM_ID} failed:", output)
                self.assertEqual([(method, path) for method, path, _ in received],
                                 [("POST", papers_path)])
                self.assertEqual(_read_journal(self.workspace_dir), journal)

    def test_a_redirect_stops_the_retry_of_a_deposit_for_the_same_problem(self) -> None:
        papers_path = f"/api/v1/math-problems/{_PROBLEM_ID}/papers"
        url, received = self._serve_exactory(("POST", papers_path))
        journal = self._record_pending_journal(url)

        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)

        self.assertIn(self._build_write_refusal_msg(url), output)
        self.assertIn(f"Record {_EARLIER_DOI} belongs to the earlier deposit for this problem. This run published"
                      f" nothing. Attaching it to problem {_PROBLEM_ID} failed:", output)
        self.assertEqual(self.other_received, [])
        self.assertEqual(self.fake_api.requests, [])
        self.assertEqual(_read_journal(self.workspace_dir), journal)


class TestExactoryRequestRedirects(fixtures.TestExactoryRequestRedirects):
    def test_a_closed_loopback_port_proves_that_no_request_was_sent(self) -> None:
        # A port that was bound and then closed refuses a connection at once. A bound port that does not listen
        # is not enough: macOS drops the connection attempt, and the client then meets a timeout, which leaves the
        # outcome unknown.
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
            probe.bind(("127.0.0.1", 0))
            closed_port = probe.getsockname()[1]
        origin = f"http://127.0.0.1:{closed_port}"
        os.environ["EXACTORY_API_URL"] = origin
        self.exactory._API_BASE_URL = self.exactory._read_checked_api_base_url()
        for method in ("POST", "GET"):
            with self.subTest(client="exactory", method=method):
                sink = io.StringIO()
                with contextlib.redirect_stderr(sink), self.assertRaises(SystemExit) as stopped:
                    self.exactory._send_request(method, "/test")
                self.assertEqual(stopped.exception.code, 1)
                self.assertIn("Then send the request again.", sink.getvalue())
                self.assertNotIn("may have applied", sink.getvalue())

        creation_advice = _draft._FailureAdvice(uncertain_msg="An uncertain creation must be checked first.")
        publish_advice = _draft._build_publish_request_advice_set(
            4242, f"{origin}/deposit/4242", None, is_new_version=False)
        with unittest.mock.patch.dict(_draft._ZENODO_API_URLS, {"sandbox": f"{origin}/api"}), \
                unittest.mock.patch.object(_draft, "_open_url", _OPEN_URL_OF_THE_COMMAND):
            for step, advice in (("creation", creation_advice), ("publication", publish_advice)):
                with self.subTest(client="zenodo", step=step):
                    sink = io.StringIO()
                    with contextlib.redirect_stderr(sink), self.assertRaises(SystemExit) as stopped:
                        _draft._call_zenodo("POST", f"{origin}/api/test", "sandbox-token", json_body={},
                                            failure_advice=advice, environment="sandbox")
                    self.assertEqual(stopped.exception.code, 1)
                    self.assertIn("cannot reach the Zenodo API", sink.getvalue())
                    self.assertIn("stays a draft" if step == "publication" else "Then run the command again.",
                                  sink.getvalue())
                    self.assertNotIn("uncertain creation", sink.getvalue())
                    self.assertNotIn("may be published already", sink.getvalue())

    def test_a_post_that_the_server_stored_before_its_redirect_is_reported_as_possibly_applied(self) -> None:
        posts_path = f"/api/v1/math-problems/{_PROBLEM_ID}/posts"
        for label, location in (("within the origin", "/api/v1/math-posts/1"),
                                ("to another origin", f"{self.other_url}/api/v1/math-posts/1")):
            with self.subTest(redirect=label):
                stored_posts = []

                def respond(method: str, path: str, stored_posts=stored_posts, location=location) -> tuple[int, dict, bytes]:
                    if method == "POST" and path == posts_path:
                        # The server applies the write, and only then answers with the redirect.
                        stored_posts.append(path)
                        return 303, {"Location": location}, b""
                    return _answer_like_exactory(method, path)
                url, received = _serve_on_loopback(self, respond)
                os.environ["EXACTORY_API_URL"] = url
                args = self.exactory._build_parser().parse_args(["post-discussion", _PROBLEM_ID, "--body", "A post."])
                self.exactory._API_BASE_URL = self.exactory._read_checked_api_base_url()
                sink = io.StringIO()

                with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(sink), \
                        self.assertRaises(SystemExit) as stopped:
                    args.handler(args)

                self.assertEqual(stopped.exception.code, 1)
                # A second run would post the same text again, so the message sends the user to check first.
                self.assertIn(build_unconfirmed_write_msg(url), sink.getvalue())
                self.assertNotIn("Then run the command again.", sink.getvalue())
                self.assertEqual([(method, path) for method, path, _ in received],
                                 [("POST", posts_path)])
                self.assertEqual(stored_posts, [posts_path])
        self.assertEqual(self.other_received, [])

    def test_a_redirect_of_a_write_within_the_origin_fails_the_request_and_is_not_followed(self) -> None:
        for method, body in (("POST", {"identifier": "10.5281/zenodo.1"}), ("PUT", {"value": 1}), ("DELETE", None)):
            for status in (301, 302, 303, 307, 308):
                with self.subTest(method=method, status=status):
                    # The target answers with success, so a followed redirect would look like the answer to the write.
                    url, received = _serve_on_loopback(self, lambda request_method, path, status=status: (
                        (status, {"Location": "/api/v1/moved"}, b"") if path == "/api/v1/target"
                        else (200, _JSON_HEADERS, b"{}")))
                    os.environ["EXACTORY_API_URL"] = url
                    self.exactory._API_BASE_URL = self.exactory._read_checked_api_base_url()
                    sink = io.StringIO()

                    with contextlib.redirect_stderr(sink), self.assertRaises(SystemExit) as stopped:
                        self.exactory._send_request(method, "/api/v1/target", body)

                    self.assertEqual(stopped.exception.code, 1)
                    self.assertEqual(sink.getvalue(), f"The exactory server at {url} answered the {method} request with"
                                                      f" a redirect. The command does not follow a redirect of a {method}"
                                                      f" request. {build_unconfirmed_write_msg(url)}\n")
                    self.assertEqual(received, [(method, "/api/v1/target", "Bearer test-key")])

    def test_a_redirect_that_needs_no_key_is_refused_the_same_way(self) -> None:
        url, received = _serve_on_loopback(
            self, lambda method, path: (302, {"Location": f"{self.other_url}{path}"}, b""))
        os.environ["EXACTORY_API_URL"] = url

        self.exactory._API_BASE_URL = self.exactory._read_checked_api_base_url()

        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as stopped:
            self.exactory._send_request("POST", "/api/v1/email-codes", {"email": "a@test.local"}, authenticated=False)

        self.assertEqual(stopped.exception.code, 1)
        self.assertEqual(received, [("POST", "/api/v1/email-codes", None)])
        self.assertEqual(self.other_received, [])

    def test_a_redirect_to_another_origin_fails_the_request_and_the_other_origin_receives_nothing(self) -> None:
        url, received = _serve_on_loopback(
            self, lambda method, path: (302, {"Location": f"{self.other_url}{path}"}, b""))
        os.environ["EXACTORY_API_URL"] = url
        sink = io.StringIO()

        self.exactory._API_BASE_URL = self.exactory._read_checked_api_base_url()

        with contextlib.redirect_stderr(sink), self.assertRaises(SystemExit) as stopped:
            self.exactory._send_request("POST", "/api/v1/reports", {"kind": "x"})

        self.assertEqual(stopped.exception.code, 1)
        self.assertEqual(sink.getvalue(), f"The exactory server at {url} answered the POST request with a redirect to"
                                          f" another origin, {self.other_url}. The command refused the redirect and"
                                          " sent nothing there. Make sure that EXACTORY_API_URL is correct."
                                          f" {build_unconfirmed_write_msg(url)}\n")
        self.assertEqual(received, [("POST", "/api/v1/reports", "Bearer test-key")])
        self.assertEqual(self.other_received, [])

    def test_a_redirect_within_the_origin_is_followed(self) -> None:
        def respond(method: str, path: str) -> tuple[int, dict, bytes]:
            if path == "/api/v1/old":
                return 302, {"Location": "/api/v1/me"}, b""
            return 200, _JSON_HEADERS, b'{"orcidId": "0000-0002-1825-0097"}'
        url, received = _serve_on_loopback(self, respond)
        os.environ["EXACTORY_API_URL"] = url

        self.exactory._API_BASE_URL = self.exactory._read_checked_api_base_url()

        self.assertEqual(self.exactory._send_request("GET", "/api/v1/old"),
                         ({"orcidId": "0000-0002-1825-0097"}, 200))

        self.assertEqual([(method, path) for method, path, _ in received], [("GET", "/api/v1/old"), ("GET", "/api/v1/me")])

    def test_the_message_names_both_origins_and_leaves_out_the_path_and_the_query(self) -> None:
        error = RefusedRedirectError("https://api.test/api/v1/me", "https://user:secret@elsewhere.test:8443/x?token=1",
                                     "GET", is_cross_origin=True)

        # A read changes nothing on the server, so its refusal keeps the advice to run the command again.
        self.assertEqual(self.exactory._build_redirect_refusal_msg(error, build_unconfirmed_write_msg("https://api.test")),
                         "The exactory server at https://api.test answered the GET request with a redirect to another"
                         " origin, https://elsewhere.test:8443. The command refused the redirect and sent nothing there."
                         " Make sure that EXACTORY_API_URL is correct. Then run the command again.")


class TestHostileZenodoLinks(fixtures.TestHostileZenodoLinks):
    def test_a_file_bucket_on_another_host_gets_neither_the_paper_nor_the_token(self) -> None:
        self.fake_api = _HostileBucketZenodoApi()
        _draft._open_url = self.fake_api

        output = self._deposit(_PROBLEM_DEPOSIT, expected_exit_code=1)

        self.assertIn("The address https://evil.test/api/files/bucket-1/paper.pdf is not under https://zenodo.org/api,"
                      " the Zenodo API of the production environment. The command sent nothing to it, and the token"
                      " stayed here.", output)
        self.assertEqual(self.requested(), [("POST", "https://zenodo.org/api/deposit/depositions")])
        self.assertNotIn("production-token", output)
        self.assertFalse((self.workspace_dir / ".exactory" / "problem-deposit.json").exists())

    def test_a_new_version_draft_on_another_host_gets_no_request_and_no_token(self) -> None:
        self._deposit(["--publish", "--creator", "Shiroshita, Ryosuke"])
        self.fake_api = _HostileDraftLinkZenodoApi()
        _draft._open_url = self.fake_api

        output = self._deposit(["--new-version", "--creator", "Shiroshita, Ryosuke"], expected_exit_code=1)

        self.assertIn("The address https://evil.test/api/deposit/depositions/4343 is not under"
                      " https://sandbox.zenodo.org/api, the Zenodo API of the sandbox environment. The command sent"
                      " nothing to it, and the token stayed here.", output)
        self.assertEqual(self.requested(), [("POST", "https://sandbox.zenodo.org/api/deposit/depositions/4242/actions/newversion")])
        self.assertNotIn("sandbox-token", output)


class TestSameOriginRedirects(fixtures.TestSameOriginRedirects):
    def test_a_caller_that_resets_the_opener_of_the_process_during_the_call_does_not_lift_the_rule(self) -> None:
        other_url, other_received = _serve_on_loopback(self, lambda method, path: (200, _JSON_HEADERS, b"{}"))
        url, _ = _serve_on_loopback(self, lambda method, path: (302, {"Location": f"{other_url}/x"}, b""))
        open_with_the_opener_of_the_process = urllib.request.urlopen

        def open_after_another_caller_resets_the_opener(*args, **kwargs):
            # Another caller ends its own call at this moment and resets the opener of the process.
            urllib.request.install_opener(None)
            return open_with_the_opener_of_the_process(*args, **kwargs)

        request = urllib.request.Request(f"{url}/start", headers={"Authorization": "Bearer secret-token"})
        with unittest.mock.patch.object(urllib.request, "urlopen", open_after_another_caller_resets_the_opener), \
                self.assertRaises(RefusedRedirectError):
            open_url_within_origin(request, timeout=10)

        self.assertEqual(other_received, [])

    def test_a_redirect_of_a_write_within_the_origin_is_refused_and_its_target_receives_nothing(self) -> None:
        publish_path = "/api/deposit/depositions/1/actions/publish"
        for status in (301, 302, 303, 307, 308):
            with self.subTest(status=status):
                # The target answers like a published deposition, so a followed redirect would look like a publish.
                url, received = _serve_on_loopback(self, lambda method, path, status=status: (
                    (status, {"Location": "/api/moved"}, b"") if path == publish_path
                    else (200, _JSON_HEADERS, b'{"doi": "10.5281/zenodo.1"}')))
                request = urllib.request.Request(f"{url}{publish_path}", method="POST",
                                                 headers={"Authorization": "Bearer secret-token"})

                with self.assertRaises(RefusedRedirectError) as refused:
                    _draft._open_url(request)

                self.assertEqual((refused.exception.method, refused.exception.is_cross_origin), ("POST", False))
                self.assertEqual(received, [("POST", publish_path, "Bearer secret-token")])

    def test_a_redirect_to_another_origin_is_refused_and_that_origin_receives_nothing(self) -> None:
        other_url, other_received = _serve_on_loopback(self, lambda method, path: (200, {}, b"{}"))
        url, received = _serve_on_loopback(
            self, lambda method, path: (302, {"Location": f"{other_url}/api/deposit/depositions"}, b""))
        request = urllib.request.Request(f"{url}/api/deposit/depositions", headers={"Authorization": "Bearer secret-token"})

        with self.assertRaises(RefusedRedirectError) as refused:
            _draft._open_url(request)

        self.assertEqual(refused.exception.target_url, f"{other_url}/api/deposit/depositions")
        self.assertEqual(received, [("GET", "/api/deposit/depositions", "Bearer secret-token")])
        self.assertEqual(other_received, [])

    def test_a_redirect_within_the_origin_is_followed(self) -> None:
        def respond(method: str, path: str) -> tuple[int, dict, bytes]:
            if path == "/api/start":
                return 302, {"Location": "/api/moved"}, b""
            return 200, _JSON_HEADERS, b'{"moved": true}'
        url, received = _serve_on_loopback(self, respond)
        request = urllib.request.Request(f"{url}/api/start", headers={"Authorization": "Bearer secret-token"})

        self.assertEqual(_draft._open_url(request), {"moved": True})

        self.assertEqual(received, [("GET", "/api/start", "Bearer secret-token"),
                                    ("GET", "/api/moved", "Bearer secret-token")])

    def test_a_redirected_write_is_not_turned_into_a_read_at_another_origin(self) -> None:
        for status in (301, 302, 303, 307, 308):
            with self.subTest(status=status):
                other_url, other_received = _serve_on_loopback(self, lambda method, path: (200, _JSON_HEADERS, b"{}"))
                url, received = _serve_on_loopback(
                    self, lambda method, path, status=status: (status, {"Location": f"{other_url}{path}"}, b""))
                request = urllib.request.Request(f"{url}/api/v1/papers", method="POST", data=b'{"identifier": "x"}',
                                                 headers={"Authorization": "Bearer secret-token"})

                with self.assertRaises(RefusedRedirectError):
                    open_url_within_origin(request, timeout=10)

                self.assertEqual(received, [("POST", "/api/v1/papers", "Bearer secret-token")])
                self.assertEqual(other_received, [])

    def test_an_opener_that_the_caller_installed_stays_installed_and_the_call_does_not_use_it(self) -> None:
        url, received = _serve_on_loopback(self, lambda method, path: (200, _JSON_HEADERS, b"{}"))
        recorder = _RecordingHandler()
        self.addCleanup(urllib.request.install_opener, None)
        urllib.request.install_opener(urllib.request.build_opener(recorder))

        with open_url_within_origin(urllib.request.Request(f"{url}/call"), timeout=10) as response:
            response.read()
        with urllib.request.urlopen(f"{url}/after", timeout=10) as response:
            response.read()

        # The call sends its request through an opener of its own, and the opener of the process stays as it was.
        self.assertEqual(recorder.urls, [f"{url}/after"])
        self.assertEqual([path for _, path, _ in received], ["/call", "/after"])

    def test_an_origin_names_the_scheme_host_and_port_and_leaves_out_the_user_name_and_the_path(self) -> None:
        for url, origin in (("https://zenodo.org/api/deposit/depositions/1?x=1", "https://zenodo.org"),
                            ("http://127.0.0.1:8080/a", "http://127.0.0.1:8080"),
                            ("https://user:secret@api.test:8443/path", "https://api.test:8443"),
                            ("http://[::1]:9000/x", "http://[::1]:9000")):
            with self.subTest(url=url):
                self.assertEqual(get_origin(url), origin)

    def test_the_handler_follows_a_read_within_the_origin_and_refuses_a_redirect_to_another_origin(self) -> None:
        handler = SameOriginRedirectHandler()
        for method in ("GET", "HEAD"):
            request = urllib.request.Request("https://zenodo.org/api/deposit/depositions/1", method=method,
                                             headers={"Authorization": "Bearer secret-token"})
            for target in ("https://zenodo.org/api/deposit/depositions/2", "https://zenodo.org/records/1"):
                with self.subTest(method=method, target=target):
                    followed = handler.redirect_request(request, io.BytesIO(), 302, "Found", {}, target)
                    self.assertEqual(followed.full_url, target)
                    self.assertEqual(followed.get_header("Authorization"), "Bearer secret-token")
        request = urllib.request.Request("https://zenodo.org/api/deposit/depositions/1",
                                         headers={"Authorization": "Bearer secret-token"})
        for target in ("https://evil.test/api/deposit/depositions/1", "http://zenodo.org/api/deposit/depositions/1",
                       "https://zenodo.org:8443/api/deposit/depositions/1", "https://sandbox.zenodo.org/api/x",
                       "https://zenodo.org.evil.test/api/x"):
            with self.subTest(target=target):
                answer = io.BytesIO()
                with self.assertRaises(RefusedRedirectError) as refused:
                    handler.redirect_request(request, answer, 302, "Found", {}, target)
                self.assertEqual((refused.exception.request_url, refused.exception.target_url,
                                  refused.exception.method, refused.exception.is_cross_origin),
                                 (request.full_url, target, "GET", True))
                # The answer that carried the redirect is closed, so nothing waits for the garbage collector.
                self.assertTrue(answer.closed)

    def test_the_handler_refuses_every_redirect_of_a_request_that_is_not_a_read(self) -> None:
        # urllib turns a POST into a GET on a 301, 302, or 303, so the answer to that GET would look like the
        # answer to the write. Within the origin too, no redirect of a write is followed.
        handler = SameOriginRedirectHandler()
        for method in ("POST", "PUT", "PATCH", "DELETE"):
            for status in (301, 302, 303, 307, 308):
                with self.subTest(method=method, status=status):
                    request = urllib.request.Request("https://api.test/api/v1/math-problems/x/papers", method=method,
                                                     data=b"{}", headers={"Authorization": "Bearer secret-token"})
                    answer = io.BytesIO()
                    with self.assertRaises(RefusedRedirectError) as refused:
                        handler.redirect_request(request, answer, status, "Moved", {}, "https://api.test/api/v1/moved")
                    self.assertEqual((refused.exception.method, refused.exception.is_cross_origin), (method, False))
                    self.assertTrue(answer.closed)
