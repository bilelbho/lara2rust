<?php

it('lists posts', function () {
    $this->get('/posts')->assertOk();
});
