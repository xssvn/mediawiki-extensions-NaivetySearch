<?php

use MediaWiki\Extension\NaivetySearch\Client;
use MediaWiki\Extension\NaivetySearch\DocumentBuilder;
use MediaWiki\Extension\NaivetySearch\NaivetySearch;
use MediaWiki\MediaWikiServices;

return [
	"NaivetySearch.Client" => static function (
		MediaWikiServices $services,
	): Client {
		$config = $services->getMainConfig();
		return new Client(
			$services->getHttpRequestFactory(),
			rtrim($config->get("NaivetySearchServer"), "/"),
			(int) $config->get("NaivetySearchTimeout"),
		);
	},
	"NaivetySearch.DocumentBuilder" => static function (
		MediaWikiServices $services,
	): DocumentBuilder {
		return new DocumentBuilder(
			$services->getConnectionProvider(),
			new NaivetySearch($services->get("NaivetySearch.Client")),
		);
	},
];
