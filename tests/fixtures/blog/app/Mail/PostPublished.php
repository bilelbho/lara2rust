<?php

namespace App\Mail;

use App\Models\Post;
use Illuminate\Mail\Mailable;

class PostPublished extends Mailable
{
    public function __construct(public Post $post) {}
}
