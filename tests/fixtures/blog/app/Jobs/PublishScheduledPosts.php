<?php

namespace App\Jobs;

use App\Models\Post;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;

class PublishScheduledPosts implements ShouldQueue
{
    use Queueable;

    public function handle(): void
    {
        Post::where('status', 'draft')->where('published_at', '<=', now())->update(['status' => 'published']);
    }
}
