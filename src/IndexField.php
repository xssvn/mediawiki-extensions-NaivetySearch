<?php

namespace MediaWiki\Extension\NaivetySearch;

use MediaWiki\Search\SearchEngine;
use MediaWiki\Search\SearchIndexFieldDefinition;

class IndexField extends SearchIndexFieldDefinition
{
	public function getMapping(SearchEngine $engine)
	{
		return ["type" => $this->type];
	}
}
