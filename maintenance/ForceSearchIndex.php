<?php

use MediaWiki\Maintenance\Maintenance;
use MediaWiki\MediaWikiServices;
use MediaWiki\Page\WikiPage;

$IP = getenv("MW_INSTALL_PATH");
if ($IP === false) {
	$IP = dirname(__DIR__, 3);
}
require_once "$IP/maintenance/Maintenance.php";

class ForceSearchIndex extends Maintenance
{
	public function __construct()
	{
		parent::__construct();
		$this->addDescription(
			"Rebuild the NaivetySearch index from the page table.",
		);
		$this->addOption(
			"from",
			"Resume after this page_id (exclusive)",
			false,
			true,
		);
		$this->setBatchSize(50);
		$this->requireExtension("NaivetySearch");
	}

	public function execute()
	{
		$services = MediaWikiServices::getInstance();
		$client = $services->get("NaivetySearch.Client");
		$builder = $services->get("NaivetySearch.DocumentBuilder");
		$factory = $services->getWikiPageFactory();
		$dbr = $services->getConnectionProvider()->getReplicaDatabase();
		$from = (int) $this->getOption("from", 0);
		$total = 0;
		$batch = $this->getBatchSize();
		$docBudget = 8 * 1024 * 1024;
		do {
			$got = 0;
			$docs = [];
			$deletes = [];
			$docBytes = 0;
			$pending = false;
			foreach (
				$dbr
					->newSelectQueryBuilder()
					->queryInfo(WikiPage::getQueryInfo())
					->where($dbr->expr("page_id", ">", $from))
					->orderBy("page_id")
					->limit($batch)
					->caller(__METHOD__)
					->fetchResultSet()
				as $row
			) {
				$got++;
				$from = (int) $row->page_id;
				$page = $factory->newFromRow($row);
				if ($page->isRedirect()) {
					$deletes[] = $from;
					continue;
				}
				$doc = $builder->build($page);
				if ($doc) {
					$docs[] = $doc;
					$docBytes +=
						strlen($doc["text"]) +
						array_sum(
							array_map("strlen", $doc["auxiliary_text"]),
						) +
						256;
					if ($docBytes >= $docBudget) {
						$client->index($docs, false);
						$total += count($docs);
						$docs = [];
						$docBytes = 0;
						$pending = true;
					}
				}
			}
			if ($deletes) {
				$client->delete($deletes, !$docs && !$pending);
			}
			if ($docs) {
				$client->index($docs, true);
				$total += count($docs);
			} elseif ($pending) {
				$client->index([], true);
			}
			if ($docs || $deletes || $pending) {
				$this->output("$total indexed (page_id $from)\n");
			}
		} while ($got === $batch);
		$this->output("Done. $total pages.\n");
	}
}

$maintClass = ForceSearchIndex::class;
require_once RUN_MAINTENANCE_IF_MAIN;
