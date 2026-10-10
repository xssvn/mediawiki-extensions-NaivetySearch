<?php

namespace MediaWiki\Extension\NaivetySearch;

use MediaWiki\JobQueue\GenericParameterJob;
use MediaWiki\JobQueue\Job;
use MediaWiki\MediaWikiServices;
use MediaWiki\Page\RedirectLookup;
use MediaWiki\Page\WikiPage;
use MediaWiki\Page\WikiPageFactory;
use MediaWiki\Title\Title;

class IndexJob extends Job implements GenericParameterJob
{
	public function __construct(array $params)
	{
		parent::__construct("naivetySearchIndex", $params);
		$this->removeDuplicates = true;
	}

	public function run()
	{
		$services = MediaWikiServices::getInstance();
		$client = $services->get("NaivetySearch.Client");
		$ids = array_map("intval", $this->params["page_ids"]);
		if ($ids === []) {
			return true;
		}
		if (!empty($this->params["delete"])) {
			$client->delete($ids);
			return true;
		}
		$builder = $services->get("NaivetySearch.DocumentBuilder");
		$factory = $services->getWikiPageFactory();
		$lookup = $services->getRedirectLookup();
		$docs = [];
		$deletes = [];
		$pages = [];
		foreach ($ids as $id) {
			$page = $factory->newFromID($id);
			if (!$page || !$page->exists()) {
				$deletes[] = $id;
				continue;
			}
			$dest = self::destination($factory, $lookup, $page);
			if ($dest === null) {
				$deletes[] = $id;
				continue;
			}
			if ($dest->getId() !== $id) {
				$deletes[] = $id;
			}
			$pages[$dest->getId()] = $dest;
		}
		foreach ($pages as $page) {
			$doc = $builder->build($page);
			if ($doc) {
				$docs[] = $doc;
			}
		}
		if ($deletes) {
			$client->delete($deletes);
		}
		if ($docs) {
			$client->index($docs);
		}
		return true;
	}

	public function getDeduplicationInfo()
	{
		$info = parent::getDeduplicationInfo();
		$ids = array_map("intval", $info["params"]["page_ids"]);
		sort($ids, SORT_NUMERIC);
		$info["params"]["page_ids"] = $ids;
		return $info;
	}

	private static function destination(
		WikiPageFactory $factory,
		RedirectLookup $lookup,
		WikiPage $page,
	): ?WikiPage {
		$seen = [];
		for ($n = 0; $n < 8; $n++) {
			$target = $lookup->getRedirectTarget($page);
			if (!$target) {
				return $page->exists() ? $page : null;
			}
			$id = $page->getId();
			if (!$id || isset($seen[$id])) {
				return null;
			}
			$seen[$id] = true;
			$title = Title::castFromLinkTarget($target);
			if (!$title || !$title->canExist()) {
				return null;
			}
			$page = $factory->newFromTitle($title);
		}
		return null;
	}
}
