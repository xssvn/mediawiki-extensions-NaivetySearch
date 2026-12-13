<?php

namespace MediaWiki\Extension\NaivetySearch;

use MediaWiki\Config\Config;
use MediaWiki\Deferred\Hook\LinksUpdateCompleteHook;
use MediaWiki\Hook\PageMoveCompleteHook;
use MediaWiki\Specials\Hook\SoftwareInfoHook;
use MediaWiki\JobQueue\JobQueueGroup;
use MediaWiki\Logging\ManualLogEntry;
use MediaWiki\Page\Hook\PageDeleteCompleteHook;
use MediaWiki\Page\Hook\PageUndeleteCompleteHook;
use MediaWiki\Page\ProperPageIdentity;
use MediaWiki\Permissions\Authority;
use MediaWiki\Revision\RevisionRecord;
use MediaWiki\Revision\SlotRecord;

class ChangeListener implements
	LinksUpdateCompleteHook,
	PageDeleteCompleteHook,
	PageMoveCompleteHook,
	PageUndeleteCompleteHook,
	SoftwareInfoHook
{
	public function __construct(
		private JobQueueGroup $jobs,
		private Config $config,
		private Client $client,
	) {}

	public function onSoftwareInfo(&$software)
	{
		try {
			$info = $this->client->health();
		} catch (\Throwable $e) {
			wfLogWarning($e->getMessage());
			return;
		}
		$ver = (string) ($info["tantivy"] ?? "");
		if (preg_match("/v(\d+\.\d+\.\d+)/", $ver, $m)) {
			$ver = $m[1];
		}
		if ($ver !== "") {
			$software[
				"[https://github.com/quickwit-oss/tantivy Tantivy]"
			] = $ver;
		}
	}

	private function push(array $pageIds, bool $delete = false): void
	{
		if (
			$this->config->get("NaivetySearchDisableUpdate") ||
			$pageIds === []
		) {
			return;
		}
		$this->jobs->lazyPush(
			new IndexJob([
				"page_ids" => array_values(array_unique($pageIds)),
				"delete" => $delete,
			]),
		);
	}

	public function onLinksUpdateComplete($linksUpdate, $ticket)
	{
		$this->push([$linksUpdate->getPageId()]);
	}

	public function onPageDeleteComplete(
		ProperPageIdentity $page,
		Authority $deleter,
		string $reason,
		int $pageID,
		RevisionRecord $deletedRev,
		ManualLogEntry $logEntry,
		int $archivedRevisionCount,
	) {
		$this->push([$pageID], true);
		$content = $deletedRev->getContent(
			SlotRecord::MAIN,
			RevisionRecord::RAW,
		);
		$target = $content ? $content->getRedirectTarget() : null;
		if ($target && $target->canExist() && $target->getId()) {
			$this->push([$target->getId()]);
		}
	}

	public function onPageMoveComplete(
		$old,
		$new,
		$user,
		$pageid,
		$redirid,
		$reason,
		$revision,
	) {
		$ids = [$pageid];
		if ($redirid) {
			$ids[] = $redirid;
		}
		$this->push($ids);
	}

	public function onPageUndeleteComplete(
		ProperPageIdentity $page,
		Authority $restorer,
		string $reason,
		RevisionRecord $restoredRev,
		ManualLogEntry $logEntry,
		int $restoredRevisionCount,
		bool $created,
		array $restoredPageIds,
	): void {
		$this->push(array_keys($restoredPageIds));
	}
}
