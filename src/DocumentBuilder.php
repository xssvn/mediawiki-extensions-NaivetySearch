<?php

namespace MediaWiki\Extension\NaivetySearch;

use MediaWiki\Page\WikiPage;
use MediaWiki\Title\Title;
use MediaWiki\Search\SearchEngine;
use Wikimedia\Rdbms\IConnectionProvider;

class DocumentBuilder
{
	public function __construct(
		private IConnectionProvider $db,
		private SearchEngine $engine,
	) {}

	public function build(WikiPage $page): ?array
	{
		$title = $page->getTitle();
		$id = $page->getId();
		if (!$id || $page->isRedirect()) {
			return null;
		}
		$handler = $page->getContentHandler();
		$output = $handler->getParserOutputForIndexing($page);
		if ($output === null) {
			return null;
		}
		$fields = $handler->getDataForSearchIndex(
			$page,
			$output,
			$this->engine,
		);
		$templates = [];
		foreach ($fields["template"] ?? [] as $t) {
			$templates[] = Title::newFromText($t)->getText();
		}
		$dbr = $this->db->getReplicaDatabase();
		$ns = $title->getNamespace();
		$redirects = [];
		foreach (
			$title->getRedirectsHere($ns === NS_MAIN ? NS_MAIN : null)
			as $redir
		) {
			$rns = $redir->getNamespace();
			// Talk/user redirects would otherwise rank as title matches.
			if ($rns === NS_MAIN || $rns === $ns) {
				$redirects[] = $redir->getPrefixedText();
			}
		}
		$incoming = (int) $dbr
			->newSelectQueryBuilder()
			->select("COUNT(*)")
			->from("pagelinks")
			->join("linktarget", null, "pl_target_id=lt_id")
			->where([
				"lt_namespace" => $ns,
				"lt_title" => $title->getDBkey(),
			])
			->caller(__METHOD__)
			->fetchField();
		return [
			"page_id" => $id,
			"namespace" => $ns,
			"title" => $title->getText(),
			"redirect" => $redirects,
			"text" => (string) ($fields["text"] ?? ""),
			"opening_text" => (string) ($fields["opening_text"] ?? ""),
			"auxiliary_text" => array_values($fields["auxiliary_text"] ?? []),
			"heading" => array_values($fields["heading"] ?? []),
			"category" => array_values($fields["category"] ?? []),
			"template" => $templates,
			"incoming_links" => $incoming,
		];
	}
}
