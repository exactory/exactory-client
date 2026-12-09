"""Focused selections of the original test_draft tests."""
from __future__ import annotations

import test_draft as fixtures
from test_draft import (
    _AnswerThatBreaksOff,
    http,
    io,
    urllib,
)


class TestZenodoAnswersThatCannotBeRead(fixtures.TestZenodoAnswersThatCannotBeRead):
    def test_a_body_that_is_not_json_or_breaks_off_ends_with_a_message_and_the_advice(self) -> None:
        broken_off = http.client.IncompleteRead(b'{"id"', 20)
        for label, answer_or_error, cause in (
                ("a body that is not JSON", io.BytesIO(b"<html>not json</html>"), "the body of the answer is not JSON"),
                ("a body that breaks off", _AnswerThatBreaksOff(broken_off), str(broken_off)),
                ("no answer before the timeout", TimeoutError("timed out"), "timed out"),
                ("a connection that drops", http.client.RemoteDisconnected("Remote end closed connection without"
                                                                           " response"),
                 "Remote end closed connection without response")):
            with self.subTest(answer=label):
                self.assertEqual(self.call_zenodo(answer_or_error), "The client cannot read the answer of the Zenodo"
                                                                    f" API. Cause: {cause}. Look at the depositions.\n")

    def test_a_request_that_did_not_go_out_names_its_cause_and_remedy(self) -> None:
        # Connection refusal proves an unsent request. InvalidURL also occurs before sending,
        # but a malformed address from Zenodo needs an address remedy instead of network advice.
        for cause, error, lead_msg, remedy_msg in (
                ("[Errno 61] Connection refused", urllib.error.URLError(ConnectionRefusedError(61, "Connection refused")),
                 "The client cannot reach the Zenodo API.", "Make sure that the network is available."),
                ("URL can't contain control characters", http.client.InvalidURL("URL can't contain control characters"),
                 "The client cannot use an address from a Zenodo answer.",
                 "Check that source and correct the address.")):
            with self.subTest(error=type(error).__name__):
                self.assertEqual(self.call_zenodo(error), f"{lead_msg} Cause: {cause}. {remedy_msg} Send it again.\n")

    def test_an_error_answer_whose_body_breaks_off_keeps_its_status_and_says_that_the_detail_is_missing(self) -> None:
        # The status decides the advice: a server error is an uncertain outcome, and a refusal is Zenodo's decision.
        for status, advice_line in ((503, "The server states no outcome for this request. Look at the depositions."),
                                    (400, "Correct the request.")):
            with self.subTest(status=status):
                broken_off = http.client.IncompleteRead(b"gate", 50)
                error = urllib.error.HTTPError("https://zenodo.org/api/deposit/depositions", status, "Zenodo error", {},
                                               _AnswerThatBreaksOff(broken_off))
                self.addCleanup(error.close)
                self.assertEqual(self.call_zenodo(error), f"The Zenodo API returned HTTP {status}.\nThe detail of the"
                                                          f" answer did not arrive in full. Cause: {broken_off}.\n"
                                                          f"{advice_line}\n")
