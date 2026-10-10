<?php

namespace MediaWiki\Extension\NaivetySearch;

use MediaWiki\Http\HttpRequestFactory;
use MediaWiki\Json\FormatJson;
use RuntimeException;

class Client
{
	public function __construct(
		private HttpRequestFactory $http,
		private string $server,
		private int $timeout,
	) {}

	public function index(array $docs, bool $commit = false): void
	{
		$this->post(
			"/index",
			["docs" => $docs, "commit" => $commit],
			max($this->timeout, 60),
		);
	}

	public function delete(array $pageIds, bool $commit = false): void
	{
		$this->post(
			"/delete",
			["page_ids" => $pageIds, "commit" => $commit],
			max($this->timeout, 60),
		);
	}

	public function search(array $body): array
	{
		return $this->post("/search", $body, $this->timeout);
	}

	public function complete(array $body): array
	{
		return $this->post("/complete", $body, $this->timeout);
	}

	public function health(): array
	{
		$req = $this->http->create(
			$this->server . "/health",
			[
				"method" => "GET",
				"timeout" => $this->timeout,
			],
			__METHOD__,
		);
		$status = $req->execute();
		if (!$status->isOK()) {
			throw new RuntimeException(
				$req->getContent() !== ""
					? $req->getContent()
					: "/health failed",
			);
		}
		$data = FormatJson::decode($req->getContent(), true);
		if (!is_array($data)) {
			throw new RuntimeException("naivety-searchd /health: invalid JSON");
		}
		return $data;
	}

	private function post(string $path, array $body, int $timeout): array
	{
		$json = FormatJson::encode($body, false, FormatJson::UTF8_OK);
		if (!is_string($json)) {
			throw new RuntimeException(
				"JSON encode failed: " . json_last_error_msg(),
			);
		}
		$req = $this->http->create(
			$this->server . $path,
			[
				"method" => "POST",
				"postData" => $json,
				"timeout" => $timeout,
				"maxTimeout" => $timeout,
			],
			__METHOD__,
		);
		$req->setHeader("Content-Type", "application/json");
		$status = $req->execute();
		if (!$status->isOK()) {
			throw new RuntimeException(
				$req->getContent() !== ""
					? $req->getContent()
					: $path . " failed",
			);
		}
		$code = $req->getStatus();
		if ($code === 204) {
			return [];
		}
		if ($code < 200 || $code >= 300) {
			throw new RuntimeException(
				"naivety-searchd $path HTTP $code: " . $req->getContent(),
			);
		}
		$data = FormatJson::decode($req->getContent(), true);
		if (!is_array($data)) {
			throw new RuntimeException("naivety-searchd $path: invalid JSON");
		}
		return $data;
	}
}
