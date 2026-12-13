<?php

namespace MediaWiki\Extension\NaivetySearch;

use MediaWiki\MediaWikiServices;
use MediaWiki\Title\Title;
use MediaWiki\Search\RevisionSearchResult;
use MediaWiki\Search\SearchResultSet;

class Result extends RevisionSearchResult
{
	public function __construct(
		Title $title,
		private string $snippet,
		private ?Title $from = null,
	) {
		parent::__construct($title);
	}

	protected function initFromTitle($title)
	{
		$this->mTitle = $title;
	}

	public function isMissingRevision()
	{
		return !$this->mTitle->isKnown();
	}

	public function getTextSnippet($terms = [])
	{
		return $this->snippet;
	}

	public function getRedirectTitle()
	{
		return $this->from;
	}

	public function getTimestamp()
	{
		return $this->mTitle->getTouched() ?: "";
	}

	public function getWordCount()
	{
		return 0;
	}

	public function getByteSize()
	{
		return null;
	}
}

class ResultSet extends SearchResultSet
{
	public function __construct(
		array $hits,
		bool $hasMore,
		private ?int $total = null,
		bool $syntax = false,
	) {
		parent::__construct($syntax, $hasMore);
		$this->results = [];
		$titles = [];
		foreach ($hits as $hit) {
			$title = Title::makeTitleSafe(
				(int) $hit["namespace"],
				strtr((string) $hit["title"], " ", "_"),
			);
			if (!$title) {
				continue;
			}
			$titles[] = $title;
			$from = empty($hit["redirected_from"])
				? null
				: Title::newFromText((string) $hit["redirected_from"]);
			if ($from) {
				$titles[] = $from;
			}
			$this->results[] = new Result(
				$title,
				(string) $hit["snippet"],
				$from,
			);
		}
		if ($titles) {
			MediaWikiServices::getInstance()
				->getLinkBatchFactory()
				->newLinkBatch($titles)
				->setCaller(__METHOD__)
				->execute();
		}
	}

	public function getTotalHits()
	{
		return $this->total;
	}
}
