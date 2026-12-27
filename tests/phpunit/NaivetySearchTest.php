<?php

namespace MediaWiki\Extension\NaivetySearch\Tests;

use MediaWiki\Extension\NaivetySearch\Client;
use MediaWiki\Extension\NaivetySearch\NaivetySearch;
use MediaWiki\Search\SearchSuggestion;
use MediaWikiIntegrationTestCase;
use RuntimeException;

/**
 * @group Database
 * @covers \MediaWiki\Extension\NaivetySearch\NaivetySearch
 */
class NaivetySearchTest extends MediaWikiIntegrationTestCase
{
	private function complete(Client $client): array
	{
		$engine = new NaivetySearch($client);
		$engine->setHookContainer(
			$this->getServiceContainer()->getHookContainer(),
		);
		$engine->setNamespaces([NS_MAIN]);
		return $engine
			->completionSearch("Tow")
			->map(
				static fn(SearchSuggestion $s) => [
					$s->getText(),
					$s->getSuggestedTitleID(),
				],
			);
	}

	public function testCompletionKeepsDaemonOrderAndDropsMissingPages()
	{
		$ids = [];
		$hits = [];
		foreach (["Tower B", "Tower A"] as $title) {
			$ids[$title] = $this->getExistingTestPage($title)->getId();
			$hits[] = [
				"page_id" => $ids[$title],
				"namespace" => NS_MAIN,
				"title" => $title,
			];
		}
		$hits[] = ["page_id" => 987654, "namespace" => NS_MAIN, "title" => "Tower gone"];
		$hits[] = ["page_id" => 987655, "namespace" => NS_MAIN, "title" => "Tower [bad]"];

		$client = $this->createMock(Client::class);
		$client->method("complete")->willReturn($hits);

		$this->assertSame(
			[["Tower B", $ids["Tower B"]], ["Tower A", $ids["Tower A"]]],
			$this->complete($client),
		);
	}

	public function testCompletionIsEmptyWhenDaemonIsDown()
	{
		$client = $this->createMock(Client::class);
		$client
			->method("complete")
			->willThrowException(new RuntimeException("/complete failed"));

		$this->expectPHPError(
			E_USER_WARNING,
			function () use ($client) {
				$this->assertSame([], $this->complete($client));
			},
			"/complete failed",
		);
	}
}
