<?php

namespace MediaWiki\Extension\NaivetySearch;

use MediaWiki\JobQueue\GenericParameterJob;
use MediaWiki\JobQueue\Job;
use MediaWiki\MediaWikiServices;

class IndexJob extends Job implements GenericParameterJob {

	public function __construct( array $params ) {
		parent::__construct( 'naivetySearchIndex', $params );
		$this->removeDuplicates = true;
	}

	public function run() {
		$services = MediaWikiServices::getInstance();
		$client = $services->get( 'NaivetySearch.Client' );
		$ids = array_map( 'intval', $this->params['page_ids'] ?? [] );
		if ( $ids === [] ) {
			return true;
		}
		if ( !empty( $this->params['delete'] ) ) {
			$client->delete( $ids );
			return true;
		}
		$builder = $services->get( 'NaivetySearch.DocumentBuilder' );
		$factory = $services->getWikiPageFactory();
		$docs = [];
		foreach ( $ids as $id ) {
			$page = $factory->newFromID( $id );
			if ( $page && $page->exists() ) {
				$doc = $builder->build( $page );
				if ( $doc ) {
					$docs[] = $doc;
				}
			}
		}
		if ( $docs ) {
			$client->index( $docs );
		}
		return true;
	}
}
