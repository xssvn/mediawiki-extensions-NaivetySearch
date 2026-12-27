<?php

namespace MediaWiki\Extension\NaivetySearch;

use MediaWiki\MediaWikiServices;
use MediaWiki\Status\Status;
use MediaWiki\Title\Title;
use MediaWiki\Search\PaginatingSearchEngine;
use MediaWiki\Search\SearchEngine;
use MediaWiki\Search\SearchSuggestion;
use MediaWiki\Search\SearchSuggestionSet;

class NaivetySearch extends SearchEngine implements PaginatingSearchEngine
{
	private Client $client;

	public function __construct(?Client $client = null)
	{
		$this->client =
			$client ??
			MediaWikiServices::getInstance()->get("NaivetySearch.Client");
	}

	public function supports($feature)
	{
		return $feature === "search-update"
			? false
			: parent::supports($feature);
	}

	public function makeSearchFieldMapping($name, $type)
	{
		return new IndexField($name, $type);
	}

	protected function doSearchText($term)
	{
		[$query, $intitle, $incategory, $hastemplate] = $this->splitKeywords(
			$term,
		);
		try {
			$data = $this->client->search([
				"query" => $query,
				"namespaces" => $this->namespaces,
				"intitle" => $intitle,
				"incategory" => $incategory,
				"hastemplate" => $hastemplate,
				"offset" => $this->offset,
				"limit" => $this->limit,
			]);
		} catch (\Throwable $e) {
			wfLogWarning($e->getMessage());
			return Status::newFatal("naivetysearch-error");
		}
		$hits = $data["hits"];
		$total = (int) $data["total"];
		return new ResultSet(
			$hits,
			$this->offset + count($hits) < $total,
			$total,
			$intitle || $incategory || $hastemplate,
		);
	}

	protected function completionSearchBackend($search)
	{
		$search = trim($search);
		if ($search === "") {
			return SearchSuggestionSet::emptySuggestionSet();
		}
		try {
			$hits = $this->client->complete([
				"prefix" => $search,
				"namespaces" => $this->namespaces,
				"limit" => $this->limit,
			]);
		} catch (\Throwable $e) {
			wfLogWarning($e->getMessage());
			return SearchSuggestionSet::emptySuggestionSet();
		}
		$suggestions = [];
		$score = count($hits);
		foreach ($hits as $hit) {
			$title = Title::makeTitleSafe(
				(int) $hit["namespace"],
				strtr((string) $hit["title"], " ", "_"),
			);
			if ($title) {
				$suggestions[] = new SearchSuggestion(
					$score--,
					$title->getPrefixedText(),
					$title,
					(int) $hit["page_id"],
				);
			}
		}
		return new SearchSuggestionSet($suggestions);
	}

	private function splitKeywords(string $term): array
	{
		$intitle = [];
		$incategory = [];
		$hastemplate = [];
		$term = preg_replace_callback(
			'/\b(intitle|incategory|hastemplate):(?:"([^"]+)"|(\S+))/i',
			static function ($m) use (&$intitle, &$incategory, &$hastemplate) {
				$val = $m[2] !== "" ? $m[2] : $m[3];
				match (strtolower($m[1])) {
					"intitle" => ($intitle[] = $val),
					"incategory" => ($incategory[] = $val),
					"hastemplate" => ($hastemplate[] = str_replace(
						"_",
						" ",
						$val,
					)),
				};
				return "";
			},
			$term,
		);
		return [
			trim(preg_replace("/\s+/", " ", $term)),
			$intitle,
			$incategory,
			$hastemplate,
		];
	}
}
