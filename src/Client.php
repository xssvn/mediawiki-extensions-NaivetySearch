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

	public function index(array $docs): void
	{
		$this->post("/index", ["docs" => $docs]);
	}

	public function delete(array $pageIds): void
	{
		$this->post("/delete", ["page_ids" => $pageIds]);
	}

	public function search(array $body): array
	{
		return $this->post("/search", $body);
	}

	public function complete(array $body): array
	{
		return $this->post("/complete", $body);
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

	private function post(string $path, array $body): array
	{
		$req = $this->http->create(
			$this->server . $path,
			[
				"method" => "POST",
				"postData" => FormatJson::encode($body),
				"timeout" => $this->timeout,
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
		if ($code === 204 || $req->getContent() === "") {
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
