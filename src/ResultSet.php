<?php

namespace MediaWiki\Extension\NaivetySearch;

use MediaWiki\Title\Title;
use RevisionSearchResult;
use SearchResultSet;

class Result extends RevisionSearchResult
{
	public function __construct(
		Title $title,
		private string $snippet,
		private ?Title $from = null,
	) {
		parent::__construct($title);
	}

	public function getTextSnippet($terms = [])
	{
		return $this->snippet;
	}

	public function getRedirectTitle()
	{
		return $this->from;
	}
}

class ResultSet extends SearchResultSet
{
	public function __construct(
		array $hits,
		bool $hasMore,
		private ?int $total = null,
	) {
		parent::__construct(false, $hasMore);
		$this->results = [];
		foreach ($hits as $hit) {
			$title = Title::makeTitleSafe(
				(int) $hit["namespace"],
				strtr((string) $hit["title"], " ", "_"),
			);
			if ($title) {
				$from = empty($hit["redirected_from"])
					? null
					: Title::newFromText((string) $hit["redirected_from"]);
				$this->results[] = new Result(
					$title,
					(string) ($hit["snippet"] ?? ""),
					$from,
				);
			}
		}
	}

	public function getTotalHits()
	{
		return $this->total;
	}
}
