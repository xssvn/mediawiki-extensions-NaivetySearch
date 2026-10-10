<?php

namespace MediaWiki\Extension\NaivetySearch;

use SearchEngine;
use SearchIndexFieldDefinition;

class IndexField extends SearchIndexFieldDefinition
{
	public function getMapping(SearchEngine $engine)
	{
		return ["type" => $this->type];
	}
}
