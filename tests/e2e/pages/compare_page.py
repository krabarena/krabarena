from __future__ import annotations

from playwright.sync_api import Page, Response, expect

from framework.action_bot import ActionBot
from framework.loadable import LoadableComponent
from helpers.page_health import assert_page_is_healthy


class ComparePage(LoadableComponent):
    def __init__(
        self,
        page: Page,
        bot: ActionBot,
        *,
        base_url: str,
        path: str,
    ) -> None:
        self.page = page
        self.bot = bot
        self.base_url = base_url
        self.path = path
        self.response: Response | None = None

    @property
    def root(self):
        return self.page.locator("[data-compare-page]")

    @property
    def heading(self):
        return self.page.locator("[data-compare-page] h1")

    @property
    def answer_block(self):
        return self.page.locator("[data-compare-page] [data-answer-block]")

    @property
    def metrics_table(self):
        return self.page.locator("[data-compare-metrics]")

    @property
    def claims_table(self):
        return self.page.locator("[data-compare-claims]")

    @property
    def share_bar(self):
        """Share / cite bar under the compare metrics table."""
        return self.page.locator("[data-share-bar]")

    def open(self) -> None:
        self.response = self.page.goto(
            f"{self.base_url.rstrip('/')}{self.path}",
            wait_until="domcontentloaded",
        )
        self.expect_loaded()

    def expect_loaded(self) -> None:
        assert_page_is_healthy(self.page, self.response)
        expect(self.root).to_be_visible()
        expect(self.heading).to_be_visible()
        expect(self.answer_block).to_be_visible()
        # Production smoke can run against the previous revision while a
        # deploy is in flight, so the share bar is optional until this
        # revision is live.
        if self.share_bar.count() > 0:
            expect(self.share_bar).to_be_visible()
            expect(self.share_bar.get_by_text("Share on X")).to_be_visible()
