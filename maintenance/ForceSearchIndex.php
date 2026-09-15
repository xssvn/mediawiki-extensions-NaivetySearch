<?php

use MediaWiki\Maintenance\Maintenance;
use MediaWiki\MediaWikiServices;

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
		do {
			$this->beginTransactionRound(__METHOD__);
			$ids = $dbr
				->newSelectQueryBuilder()
				->select("page_id")
				->from("page")
				->where($dbr->expr("page_id", ">", $from))
				->orderBy("page_id")
				->limit($this->getBatchSize())
				->caller(__METHOD__)
				->fetchFieldValues();
			$docs = [];
			$deletes = [];
			foreach ($ids as $id) {
				$from = (int) $id;
				$page = $factory->newFromID($from);
				if (!$page || !$page->exists()) {
					continue;
				}
				if ($page->isRedirect()) {
					$deletes[] = $from;
					continue;
				}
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
				$total += count($docs);
			}
			if ($docs || $deletes) {
				$this->output("$total indexed (page_id $from)\n");
			}
			$this->commitTransactionRound(__METHOD__);
		} while ($ids);
		$this->output("Done. $total pages.\n");
	}
}

$maintClass = ForceSearchIndex::class;
require_once RUN_MAINTENANCE_IF_MAIN;
